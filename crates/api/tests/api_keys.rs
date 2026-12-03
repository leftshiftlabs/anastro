//! API keys and operator recovery through the API, on real Postgres
//! (`just test`): personal and service-account keys as enrolled endpoints,
//! narrowed to their projects and scopes; recovery with the operator
//! bundle's key.

use std::sync::Arc;
use std::time::Duration;

use anastro_api::auth::settings::AuthSettings;
use anastro_api::{AppState, ServeOptions, app};
use anastro_api_types::credentials::{RECOVERY_CONTEXT, RecoveryClaims, RecoveryDevice};
use anastro_db::orgs::{self, Created};
use anastro_db::{Db, PgPool};
use anastro_iroh_transport::{EndpointId, Peer, SecretKey};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use data_encoding::BASE64URL_NOPAD as B64;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

#[derive(Clone, Copy)]
enum As {
    Anonymous,
    /// An iroh peer: a device, or an API key.
    Device(EndpointId),
}

struct Api(Router);

impl Api {
    fn new(pool: PgPool, auth: AuthSettings) -> Self {
        Self(app(
            AppState {
                db: Some(pool.into()),
                auth: Arc::new(auth),
                ..Default::default()
            },
            ServeOptions { ui_dir: None },
        ))
    }

    async fn call(
        &self,
        who: As,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(path);
        if body.is_some() {
            req = req.header("content-type", "application/json");
        }
        let mut req = req
            .body(body.map_or(Body::empty(), |b| Body::from(b.to_string())))
            .unwrap();
        if let As::Device(id) = who {
            req.extensions_mut().insert(Peer(id));
        }
        let res = self.0.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    async fn get(&self, who: As, path: &str) -> (StatusCode, Value) {
        self.call(who, Method::GET, path, None).await
    }

    async fn post(&self, who: As, path: &str, body: Value) -> (StatusCode, Value) {
        self.call(who, Method::POST, path, Some(body)).await
    }

    /// Register a fresh key pair's public key with `body`; the key as a peer,
    /// and the response.
    async fn key(&self, who: As, path: &str, mut body: Value) -> (As, StatusCode, Value) {
        let key = SecretKey::generate().public();
        body["endpoint_id"] = json!(key.to_string());
        let (status, v) = self.post(who, path, body).await;
        (As::Device(key), status, v)
    }

    /// Who `who` is to the API: its name, or None.
    async fn name(&self, who: As) -> Option<String> {
        let (_, me) = self.get(who, "/v1/auth/whoami").await;
        me["name"].as_str().map(str::to_owned)
    }
}

async fn user(pool: &PgPool, name: &str, cluster_role: Option<&str>) -> (Uuid, As) {
    let key = SecretKey::generate().public();
    let mut tx = pool.begin().await.unwrap();
    let id = anastro_db::auth::create_user(&mut tx, name, cluster_role)
        .await
        .unwrap();
    anastro_db::auth::add_device(&mut tx, id, &key.to_string(), "laptop", None)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    (id, As::Device(key))
}

async fn org_with_projects(db: &Db, owner: Uuid) -> (Uuid, Uuid, Uuid) {
    let Created::Created(org) = orgs::create_org(db, "acme", owner).await.unwrap() else {
        panic!()
    };
    let mut ids = Vec::new();
    for name in ["api", "web"] {
        let Created::Created(p) = orgs::create_project(db, org.id, name, None, Some(owner), "test")
            .await
            .unwrap()
        else {
            panic!()
        };
        ids.push(p.id);
    }
    (org.id, ids[0], ids[1])
}

/// Whether `endpoint` is in the enrolled set the relays and nodes admit.
async fn enrolled(db: &Db, endpoint: As) -> bool {
    let As::Device(id) = endpoint else {
        return false;
    };
    anastro_db::auth::identities(db)
        .await
        .unwrap()
        .contains_key(&id.to_string())
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn personal_keys_act_within_their_scopes(pool: PgPool) {
    let api = Api::new(pool.clone(), AuthSettings::default());
    let db = Db::from(pool.clone());
    let (alice, device) = user(&pool, "alice", Some("cluster:admin")).await;
    let (_, api_project, web_project) = org_with_projects(&db, alice).await;

    // A key for everything Alice can do: only its public key is registered,
    // and it's enrolled, so relays and nodes admit it.
    let (full, status, made) = api
        .key(
            device,
            "/v1/auth/keys",
            json!({ "name": "ci", "ttl_seconds": 3600 }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let As::Device(full_id) = full else { panic!() };
    assert_eq!(made["endpoint_id"], json!(full_id.to_string()));
    let id = made["id"].as_str().unwrap().to_owned();
    assert!(enrolled(&db, full).await);
    let (_, me) = api.get(full, "/v1/auth/whoami").await;
    assert_eq!(
        (&me["name"], &me["device"], &me["cluster_role"]),
        (
            &json!("alice"),
            &json!(format!("key:{full_id}")),
            &json!("cluster:admin")
        )
    );
    assert_eq!(
        api.get(full, &format!("/v1/projects/{web_project}"))
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(api.get(full, "/v1/cluster/orgs").await.0, StatusCode::OK);
    // It makes no keys, and takes no sensitive action: those need the
    // person's device, which can.
    let (_, status, _) = api
        .key(full, "/v1/auth/keys", json!({ "ttl_seconds": 3600 }))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let laptop =
        || json!({ "endpoint_id": SecretKey::generate().public().to_string(), "name": "laptop" });
    let (status, problem) = api.post(full, "/v1/auth/devices", laptop()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(problem["type"], "about:blank", "{problem}");
    assert_eq!(
        api.post(device, "/v1/auth/devices", laptop()).await.0,
        StatusCode::CREATED
    );
    // A public key that's already somebody's can't be a key too.
    let As::Device(laptop_key) = device else {
        panic!()
    };
    let (status, _) = api
        .post(
            device,
            "/v1/auth/keys",
            json!({ "endpoint_id": laptop_key.to_string(), "ttl_seconds": 600 }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = api
        .post(
            device,
            "/v1/auth/keys",
            json!({ "endpoint_id": full_id.to_string(), "ttl_seconds": 600 }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Read-only, in one project: nothing outside it, nothing but GETs.
    let (narrow, status, made) = api
        .key(
            device,
            "/v1/auth/keys",
            json!({ "name": "dash", "ttl_seconds": 600, "scopes": ["read"], "projects": [api_project] }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    assert_eq!(
        api.get(narrow, &format!("/v1/projects/{api_project}"))
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        api.get(narrow, &format!("/v1/projects/{web_project}"))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let (status, problem) = api
        .call(
            narrow,
            Method::PATCH,
            &format!("/v1/projects/{api_project}"),
            Some(json!({ "name": "api2" })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(
        problem["detail"].as_str().unwrap().contains("scopes"),
        "{problem}"
    );
    let (status, problem) = api.get(narrow, "/v1/orgs").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "outside any project");
    assert!(problem["detail"].as_str().unwrap().contains("projects"));
    assert_eq!(
        api.get(narrow, "/v1/cluster/orgs").await.0,
        StatusCode::FORBIDDEN
    );
    let (_, me) = api.get(narrow, "/v1/auth/whoami").await;
    assert_eq!(
        me["cluster_role"],
        Value::Null,
        "no cluster role in a project"
    );

    // One operation, wherever Alice reaches.
    let (rename, _, _) = api
        .key(
            device,
            "/v1/auth/keys",
            json!({ "ttl_seconds": 600, "scopes": ["rename_project"] }),
        )
        .await;
    let (status, _) = api
        .call(
            rename,
            Method::PATCH,
            &format!("/v1/projects/{web_project}"),
            Some(json!({ "name": "site" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        api.get(rename, &format!("/v1/projects/{web_project}"))
            .await
            .0,
        StatusCode::FORBIDDEN
    );

    // What isn't a key.
    for bad in [
        json!({ "ttl_seconds": 30 }),
        json!({ "ttl_seconds": 91 * 86400 }),
        json!({ "ttl_seconds": 600, "scopes": ["root"] }),
        json!({ "ttl_seconds": 600, "projects": [] }),
        json!({ "ttl_seconds": 600, "name": "" }),
    ] {
        let (_, status, body) = api.key(device, "/v1/auth/keys", bad.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
    }
    let (status, _) = api
        .post(
            device,
            "/v1/auth/keys",
            json!({ "endpoint_id": "not-a-key", "ttl_seconds": 600 }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (_, status, _) = api
        .key(
            device,
            "/v1/auth/keys",
            json!({ "ttl_seconds": 600, "projects": [Uuid::now_v7()] }),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let short = Api::new(
        pool.clone(),
        AuthSettings {
            api_key_max: Duration::from_secs(3600),
            ..Default::default()
        },
    );
    let (_, status, _) = short
        .key(device, "/v1/auth/keys", json!({ "ttl_seconds": 7200 }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "[auth] api_key_max_ttl");

    let (_, list) = api.get(device, "/v1/auth/keys").await;
    assert_eq!(list.as_array().unwrap().len(), 3);

    // Audit records name the credential and the key.
    let (n,): (i64,) = sqlx::query_as(
        "select count(*) from core.events where type = 'audit.request'          and payload->>'credential' = 'api_key' and payload->>'key' = $1",
    )
    .bind(&id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(n >= 1, "the denied key creation, at least");

    // Revoked, expired, or its user disabled: no key, and out of the
    // enrolled set.
    let (status, _) = api
        .call(device, Method::DELETE, &format!("/v1/auth/keys/{id}"), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(api.name(full).await, None);
    assert!(!enrolled(&db, full).await);
    sqlx::query(
        "update auth.api_keys set expires_at = now() - interval '1 second' where name = 'dash'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(api.name(narrow).await, None);
    assert!(!enrolled(&db, narrow).await);
    assert_eq!(api.name(rename).await.as_deref(), Some("alice"));
    sqlx::query("update auth.users set disabled_at = now() where name = 'alice'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(api.name(rename).await, None);
    assert!(!enrolled(&db, rename).await);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn service_accounts_get_api_keys(pool: PgPool) {
    let api = Api::new(pool.clone(), AuthSettings::default());
    let db = Db::from(pool.clone());
    let (alice, device) = user(&pool, "alice", None).await;
    let (org, api_project, _) = org_with_projects(&db, alice).await;
    let Created::Created(sa) =
        orgs::create_service_account(&db, org, None, "ci", "admin", Some(alice), "test")
            .await
            .unwrap()
    else {
        panic!()
    };
    let path = format!("/v1/service-accounts/{}/api-keys", sa.id);
    let (key, status, made) = api
        .key(
            device,
            &path,
            json!({ "name": "deploys", "ttl_seconds": 30 * 86400, "projects": [api_project] }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let (_, me) = api.get(key, "/v1/auth/whoami").await;
    assert_eq!(
        (&me["kind"], &me["name"]),
        (&json!("service_account"), &json!("ci"))
    );
    assert!(enrolled(&db, key).await);
    // It makes no keys of its own.
    let (_, status, _) = api.key(key, &path, json!({ "ttl_seconds": 600 })).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (_, list) = api.get(device, &path).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    // Another user's project is beyond it.
    let (bob, _) = user(&pool, "bob", None).await;
    let Created::Created(other) = orgs::create_org(&db, "other", bob).await.unwrap() else {
        panic!()
    };
    let Created::Created(elsewhere) =
        orgs::create_project(&db, other.id, "x", None, Some(bob), "test")
            .await
            .unwrap()
    else {
        panic!()
    };
    let (_, status, _) = api
        .key(
            device,
            &path,
            json!({ "ttl_seconds": 600, "projects": [elsewhere.id] }),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // The short-lived tokens are gone.
    let (status, _) = api
        .post(
            device,
            &format!("/v1/service-accounts/{}/tokens", sa.id),
            json!({}),
        )
        .await;
    assert!(
        matches!(
            status,
            StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
        ),
        "{status}"
    );
    // Revoking the account's keys revokes these too.
    let (status, _) = api
        .post(
            device,
            &format!("/v1/service-accounts/{}/revoke-keys", sa.id),
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(api.name(key).await, None);
    assert!(!enrolled(&db, key).await);
}

/// A recovery request, signed by `key`, enrolling `device`.
fn recovery(
    key: &SecretKey,
    user: Option<&str>,
    nonce: Uuid,
    issued_at: i64,
    device: EndpointId,
) -> Value {
    let claims = serde_json::to_vec(&RecoveryClaims {
        user: user.map(str::to_owned),
        nonce,
        issued_at,
        device: RecoveryDevice {
            endpoint_id: device.to_string(),
            name: "laptop".into(),
        },
    })
    .unwrap();
    let sig = key.sign(&[RECOVERY_CONTEXT, &claims].concat());
    json!({ "claims": B64.encode(&claims), "signature": B64.encode(&sig.to_bytes()) })
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn the_operator_bundle_recovers_admins(pool: PgPool) {
    let db = Db::from(pool.clone());
    anastro_db::auth::bootstrap_admin(&db, "admin", &SecretKey::generate().public().to_string())
        .await
        .unwrap();
    user(&pool, "bob", None).await;
    let key = SecretKey::generate();
    let api = Api::new(
        pool.clone(),
        AuthSettings {
            recovery_key: Some(key.public()),
            ..Default::default()
        },
    );
    let bundle = As::Device(key.public());
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let laptop = SecretKey::generate().public();

    // Only over iroh from the recovery key itself, even when signed by it.
    let request = recovery(&key, None, Uuid::new_v4(), now, laptop);
    let stranger = As::Device(SecretKey::generate().public());
    for who in [As::Anonymous, stranger] {
        let (status, body) = api.post(who, "/v1/auth/recovery", request.clone()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    }
    // And the recovery key does nothing else, public or not.
    assert_eq!(
        api.get(As::Device(key.public()), "/v1/version").await.0,
        StatusCode::FORBIDDEN
    );

    // The first admin, by default: this device is theirs now.
    let (status, recovered) = api
        .post(
            As::Device(key.public()),
            "/v1/auth/recovery",
            request.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{recovered}");
    assert_eq!(recovered["user"], "admin");
    assert_eq!(recovered["device"]["endpoint_id"], laptop.to_string());
    let (_, me) = api.get(As::Device(laptop), "/v1/auth/whoami").await;
    assert_eq!(
        (&me["kind"], &me["name"]),
        (&json!("user"), &json!("admin"))
    );
    // Once per request, and a key that's enrolled isn't enrolled again.
    let (status, _) = api.post(bundle, "/v1/auth/recovery", request).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = api
        .post(
            As::Device(key.public()),
            "/v1/auth/recovery",
            recovery(&key, None, Uuid::new_v4(), now, laptop),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Stale, someone else's key, tampered with: refused.
    let other = SecretKey::generate().public();
    let stale = recovery(&key, None, Uuid::new_v4(), now - 600, other);
    let forged = recovery(&SecretKey::generate(), None, Uuid::new_v4(), now, other);
    let mut tampered = recovery(&key, None, Uuid::new_v4(), now, other);
    tampered["claims"] = json!(
        B64.encode(
            &serde_json::to_vec(&RecoveryClaims {
                user: Some("bob".into()),
                nonce: Uuid::new_v4(),
                issued_at: now,
                device: RecoveryDevice {
                    endpoint_id: other.to_string(),
                    name: "laptop".into(),
                },
            })
            .unwrap()
        )
    );
    for bad in [stale, forged, tampered] {
        let (status, body) = api
            .post(As::Device(key.public()), "/v1/auth/recovery", bad)
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    }
    // Only cluster admins.
    let (status, _) = api
        .post(
            As::Device(key.public()),
            "/v1/auth/recovery",
            recovery(&key, Some("bob"), Uuid::new_v4(), now, other),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // Without the key's public half, nothing to check against.
    let keyless = Api::new(pool.clone(), AuthSettings::default());
    let (status, _) = keyless
        .post(
            As::Device(key.public()),
            "/v1/auth/recovery",
            recovery(&key, None, Uuid::new_v4(), now, other),
        )
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let (events,): (i64,) = sqlx::query_as(
        "select count(*) from core.events where type = 'user.recovered' and payload->>'via' = 'operator_bundle'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(events, 1);
}

/// `request` with the ML-DSA half by the key derived from `key`, or `by`'s.
fn with_ml_dsa(mut request: Value, by: &SecretKey) -> Value {
    let claims = B64
        .decode(request["claims"].as_str().unwrap().as_bytes())
        .unwrap();
    let pq = anastro_pqsig::PqKey::from_ed25519_seed(&by.to_bytes());
    request["pq"] = json!({
        "key": pq.public().to_base64(),
        "signature": anastro_pqsig::encode_signature(&pq.sign(&[RECOVERY_CONTEXT, &claims].concat())),
    });
    request
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_pinned_recovery_key_signs_with_ml_dsa_too(pool: PgPool) {
    anastro_db::auth::bootstrap_admin(
        &Db::from(pool.clone()),
        "admin",
        &SecretKey::generate().public().to_string(),
    )
    .await
    .unwrap();
    let key = SecretKey::generate();
    let api = Api::new(
        pool.clone(),
        AuthSettings {
            recovery_key: Some(key.public()),
            recovery_ml_dsa_key: Some(
                anastro_pqsig::PqKey::from_ed25519_seed(&key.to_bytes())
                    .public()
                    .fingerprint(),
            ),
            ..Default::default()
        },
    );
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let laptop = SecretKey::generate().public();
    let post = |body: Value| api.post(As::Device(key.public()), "/v1/auth/recovery", body);

    // Ed25519 alone, or with another key's ML-DSA half: refused.
    let (status, body) = post(recovery(&key, None, Uuid::new_v4(), now, laptop)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert!(body.to_string().contains("ML-DSA"), "{body}");
    let other = SecretKey::generate();
    let (status, body) = post(with_ml_dsa(
        recovery(&key, None, Uuid::new_v4(), now, laptop),
        &other,
    ))
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    // Both halves, by the recovery key: recovered.
    let (status, body) = post(with_ml_dsa(
        recovery(&key, None, Uuid::new_v4(), now, laptop),
        &key,
    ))
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

/// Browsers have no sign-in of their own (§18.2): a cookie, even one shaped
/// like the old web session's, identifies nobody, and the sign-in endpoints
/// are gone.
#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn cookies_identify_nobody(pool: PgPool) {
    let api = Api::new(pool.clone(), AuthSettings::default());
    let (_, device) = user(&pool, "alice", Some("cluster:admin")).await;
    let cookie = |path: &str| {
        Request::builder()
            .uri(path)
            .header("cookie", "anastro_session=anything; anastro_oidc=x")
            .header("origin", "https://ui.example.test")
            .header("host", "ui.example.test")
            .body(Body::empty())
            .unwrap()
    };
    let res = api.0.clone().oneshot(cookie("/v1/orgs")).await.unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    let res = api
        .0
        .clone()
        .oneshot(cookie("/v1/auth/whoami"))
        .await
        .unwrap();
    let body: Value =
        serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body["kind"], "anonymous");
    for path in [
        "/v1/auth/methods",
        "/v1/auth/sessions",
        "/v1/auth/passkeys",
        "/v1/auth/web-logins",
        "/v1/auth/oidc/google/sign-in",
        "/v1/auth/cloudflare-access/sign-in",
    ] {
        let (status, _) = api.post(device, path, json!({})).await;
        assert!(
            matches!(
                status,
                StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
            ),
            "{path}: {status}"
        );
    }
    // The device itself is still who it is.
    assert_eq!(api.get(device, "/v1/orgs").await.0, StatusCode::OK);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn revoked_before_refuses_what_came_before(pool: PgPool) {
    let api = Api::new(pool.clone(), AuthSettings::default());
    let db = Db::from(pool.clone());
    let (alice, device) = user(&pool, "alice", None).await;
    let (_, project, other) = org_with_projects(&db, alice).await;
    let key = |api: &Api| {
        let api = api.0.clone();
        async move {
            let (k, status, made) = Api(api)
                .key(
                    device,
                    "/v1/auth/keys",
                    json!({ "name": "ci", "ttl_seconds": 3600 }),
                )
                .await;
            assert_eq!(status, StatusCode::CREATED, "{made}");
            k
        }
    };

    // Disabling a user and enabling them again brings back their devices,
    // but not the keys they had.
    let before = key(&api).await;
    assert_eq!(api.name(before).await.as_deref(), Some("alice"));
    for sql in [
        "update auth.users set disabled_at = now() where id = $1",
        "update auth.users set disabled_at = null where id = $1",
    ] {
        sqlx::query(sql).bind(alice).execute(&pool).await.unwrap();
    }
    assert_eq!(api.name(before).await, None);
    assert!(!enrolled(&db, before).await);
    assert_eq!(api.name(device).await.as_deref(), Some("alice"));

    // Revoking your tokens refuses the keys made before, not after.
    let kept = key(&api).await;
    assert_eq!(api.name(kept).await.as_deref(), Some("alice"));
    let (status, _) = api
        .call(device, Method::POST, "/v1/auth/revoke-tokens", None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(api.name(kept).await, None);
    let after = key(&api).await;
    assert_eq!(api.name(after).await.as_deref(), Some("alice"));
    assert_eq!(api.name(device).await.as_deref(), Some("alice"));

    // A project's owner revokes the tokens about it: its threads' tokens
    // stop, and new ones work.
    let thread = |project: Uuid| {
        let pool = pool.clone();
        async move {
            let id = Uuid::now_v7();
            sqlx::query(
                "insert into threads.threads (id, project_id, title, acting_as, created_by, access) \
                 values ($1, $2, 't', $3, $3, 'supervised')",
            )
            .bind(id)
            .bind(project)
            .bind(alice)
            .execute(&pool)
            .await
            .unwrap();
            id
        }
    };
    let (here, there) = (thread(project).await, thread(other).await);
    let mint = |t: Uuid| {
        let db = db.clone();
        async move {
            anastro_db::threads::mint_token(&db, t)
                .await
                .unwrap()
                .unwrap()
                .0
        }
    };
    let (old, unrelated) = (mint(here).await, mint(there).await);
    let path = format!("/v1/projects/{project}/revoke-tokens");
    let (status, _) = api.call(kept, Method::POST, &path, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "a revoked key can't");
    let (status, _) = api.call(device, Method::POST, &path, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let live = |token: String| {
        let db = db.clone();
        async move {
            anastro_db::threads::identify_token(&db, &token)
                .await
                .unwrap()
                .is_some()
        }
    };
    assert!(!live(old).await);
    assert!(live(unrelated).await);
    assert!(live(mint(here).await).await);
    let (_, audit) = api
        .get(device, "/v1/orgs/acme/audit?action=project.tokens_revoked")
        .await;
    assert_eq!(audit.as_array().map(Vec::len), Some(1), "{audit}");
}
