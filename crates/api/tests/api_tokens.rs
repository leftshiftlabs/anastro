//! API tokens and operator recovery through the API, on real Postgres
//! (`just test`): personal and service-account tokens as bearer tokens,
//! narrowed to their projects and scopes; recovery links signed for with
//! the operator bundle's key.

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
enum As<'a> {
    Anonymous,
    Device(EndpointId),
    Token(&'a str),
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
        who: As<'_>,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(path);
        if body.is_some() {
            req = req.header("content-type", "application/json");
        }
        if let As::Token(t) = who {
            req = req.header("authorization", format!("Bearer {t}"));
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

    async fn get(&self, who: As<'_>, path: &str) -> (StatusCode, Value) {
        self.call(who, Method::GET, path, None).await
    }

    async fn post(&self, who: As<'_>, path: &str, body: Value) -> (StatusCode, Value) {
        self.call(who, Method::POST, path, Some(body)).await
    }

    /// A token for `who`, or the response refusing one.
    async fn token(&self, who: As<'_>, path: &str, body: Value) -> (StatusCode, Value) {
        self.post(who, path, body).await
    }
}

async fn user(pool: &PgPool, name: &str, cluster_role: Option<&str>) -> (Uuid, As<'static>) {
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

fn secret(v: &Value) -> String {
    v["token"].as_str().expect("the token, once").to_owned()
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn personal_tokens_act_within_their_scopes(pool: PgPool) {
    let api = Api::new(pool.clone(), AuthSettings::default());
    let db = Db::from(pool.clone());
    let (alice, device) = user(&pool, "alice", Some("cluster:admin")).await;
    let (_, api_project, web_project) = org_with_projects(&db, alice).await;

    // A token for everything Alice can do: shown once, stored as a hash.
    let (status, full) = api
        .token(
            device,
            "/v1/auth/tokens",
            json!({ "name": "ci", "ttl_seconds": 3600 }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{full}");
    let full_token = secret(&full);
    assert!(full_token.starts_with("anastro_at_"));
    assert!(full_token.starts_with(full["prefix"].as_str().unwrap()));
    let id = full["id"].as_str().unwrap().to_owned();
    let (leaked,): (i64,) = sqlx::query_as(
        "select (select count(*) from core.events where payload::text like '%' || right($1, 64) || '%') \
              + (select count(*) from auth.api_tokens where encode(secret_hash, 'hex') = right($1, 64))",
    )
    .bind(&full_token)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(leaked, 0, "the secret is nowhere at rest");
    let full = As::Token(&full_token);
    let (_, me) = api.get(full, "/v1/auth/whoami").await;
    assert_eq!(
        (&me["name"], &me["device"], &me["cluster_role"]),
        (
            &json!("alice"),
            &json!(format!("token:{id}")),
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
    // It makes no tokens, and takes no sensitive action: those need the
    // person's device, which can.
    let (status, _) = api
        .token(full, "/v1/auth/tokens", json!({ "ttl_seconds": 3600 }))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let laptop = || json!({ "endpoint_id": SecretKey::generate().public().to_string(), "name": "laptop" });
    let (status, problem) = api.post(full, "/v1/auth/devices", laptop()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(problem["type"], "about:blank", "{problem}");
    assert_eq!(
        api.post(device, "/v1/auth/devices", laptop()).await.0,
        StatusCode::CREATED
    );

    // Read-only, in one project: nothing outside it, nothing but GETs.
    let (status, narrow) = api
        .token(
            device,
            "/v1/auth/tokens",
            json!({ "name": "dash", "ttl_seconds": 600, "scopes": ["read"], "projects": [api_project] }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{narrow}");
    let narrow_token = secret(&narrow);
    let narrow = As::Token(&narrow_token);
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
    let (_, rename) = api
        .token(
            device,
            "/v1/auth/tokens",
            json!({ "ttl_seconds": 600, "scopes": ["rename_project"] }),
        )
        .await;
    let rename_token = secret(&rename);
    let rename = As::Token(&rename_token);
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

    // What isn't a token.
    for bad in [
        json!({ "ttl_seconds": 30 }),
        json!({ "ttl_seconds": 91 * 86400 }),
        json!({ "ttl_seconds": 600, "scopes": ["root"] }),
        json!({ "ttl_seconds": 600, "projects": [] }),
        json!({ "ttl_seconds": 600, "name": "" }),
    ] {
        let (status, body) = api.token(device, "/v1/auth/tokens", bad.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
    }
    let (status, _) = api
        .token(
            device,
            "/v1/auth/tokens",
            json!({ "ttl_seconds": 600, "projects": [Uuid::now_v7()] }),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let short = Api::new(
        pool.clone(),
        AuthSettings {
            api_token_max: Duration::from_secs(3600),
            ..Default::default()
        },
    );
    let (status, _) = short
        .token(device, "/v1/auth/tokens", json!({ "ttl_seconds": 7200 }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "[auth] api_token_max_ttl");

    // Listed without their secrets.
    let (_, list) = api.get(device, "/v1/auth/tokens").await;
    let list = list.as_array().unwrap();
    assert_eq!(list.len(), 3);
    assert!(list.iter().all(|t| t["token"].is_null()));

    // Audit records name the credential and the token.
    let (n,): (i64,) = sqlx::query_as(
        "select count(*) from core.events where type = 'audit.request' \
         and payload->>'credential' = 'api_token' and payload->>'token' = $1",
    )
    .bind(&id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(n >= 1, "the denied token creation, at least");

    // Revoked, expired, forged, or its user disabled: no token.
    let (status, _) = api
        .call(
            device,
            Method::DELETE,
            &format!("/v1/auth/tokens/{id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        api.get(full, "/v1/auth/whoami").await.0,
        StatusCode::UNAUTHORIZED
    );
    sqlx::query(
        "update auth.api_tokens set expires_at = now() - interval '1 second' where name = 'dash'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        api.get(narrow, "/v1/auth/whoami").await.0,
        StatusCode::UNAUTHORIZED
    );
    let forged = format!(
        "{}{}",
        &rename_token[..rename_token.len() - 64],
        "0".repeat(64)
    );
    assert_eq!(
        api.get(As::Token(&forged), "/v1/auth/whoami").await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(api.get(rename, "/v1/auth/whoami").await.0, StatusCode::OK);
    sqlx::query("update auth.users set disabled_at = now() where name = 'alice'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        api.get(rename, "/v1/auth/whoami").await.0,
        StatusCode::UNAUTHORIZED
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn service_accounts_get_api_tokens(pool: PgPool) {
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
    let path = format!("/v1/service-accounts/{}/api-tokens", sa.id);
    // Longer than its own short tokens, which last a day at most.
    let (status, t) = api
        .token(
            device,
            &path,
            json!({ "name": "deploys", "ttl_seconds": 30 * 86400, "projects": [api_project] }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{t}");
    let token = secret(&t);
    let bearer = As::Token(&token);
    let (_, me) = api.get(bearer, "/v1/auth/whoami").await;
    assert_eq!(
        (&me["kind"], &me["name"]),
        (&json!("service_account"), &json!("ci"))
    );
    // It mints no tokens of its own.
    let (status, _) = api
        .token(bearer, &path, json!({ "ttl_seconds": 600 }))
        .await;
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
    let (status, _) = api
        .token(
            device,
            &path,
            json!({ "ttl_seconds": 600, "projects": [elsewhere.id] }),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // Revoking the account's tokens revokes these too.
    let (status, _) = api
        .post(
            device,
            &format!("/v1/service-accounts/{}/revoke-tokens", sa.id),
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        api.get(bearer, "/v1/auth/whoami").await.0,
        StatusCode::UNAUTHORIZED
    );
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
        .post(As::Device(key.public()), "/v1/auth/recovery", request.clone())
        .await;
    assert_eq!(status, StatusCode::CREATED, "{recovered}");
    assert_eq!(recovered["user"], "admin");
    assert_eq!(recovered["device"]["endpoint_id"], laptop.to_string());
    let (_, me) = api.get(As::Device(laptop), "/v1/auth/whoami").await;
    assert_eq!((&me["kind"], &me["name"]), (&json!("user"), &json!("admin")));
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
    let res = api.0.clone().oneshot(cookie("/v1/auth/whoami")).await.unwrap();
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
            matches!(status, StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED),
            "{path}: {status}"
        );
    }
    // The device itself is still who it is.
    assert_eq!(api.get(device, "/v1/orgs").await.0, StatusCode::OK);
}
