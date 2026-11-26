//! Orgs, projects, members and service accounts through the API, on real
//! Postgres (`just test`): each request as the principal it would come from.

use anastro_api::auth::{Kind, Principal, resource};
use anastro_api::{AppState, ServeOptions, app};
use anastro_db::{Db, PgPool};
use anastro_iroh_transport::{EndpointId, Peer, SecretKey};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

#[derive(Clone, Copy)]
enum As {
    /// An iroh peer: a device, or an API key.
    Device(EndpointId),
}

/// A key-registration body for a fresh key pair, and the key as a peer.
fn key_body(mut body: Value) -> (Value, As) {
    let key = SecretKey::generate().public();
    body["endpoint_id"] = json!(key.to_string());
    (body, As::Device(key))
}

struct Api(Router);

impl Api {
    fn new(pool: PgPool) -> Self {
        Self(app(
            AppState {
                db: Some(pool.into()),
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
        let As::Device(id) = who;
        req.extensions_mut().insert(Peer(id));
        let res = self.0.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    async fn get(&self, who: As, path: &str) -> (StatusCode, Value) {
        self.call(who, Method::GET, path, None).await
    }
}

/// A user with one device, and that device's key.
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

async fn service_account(
    db: &Db,
    org: Uuid,
    project: Option<Uuid>,
    name: &str,
    role: &str,
    creator: Uuid,
) -> anastro_db::orgs::ServiceAccount {
    let anastro_db::orgs::Created::Created(sa) = anastro_db::orgs::create_service_account(
        db,
        org,
        project,
        name,
        role,
        Some(creator),
        "test",
    )
    .await
    .unwrap() else {
        panic!()
    };
    sa
}

fn names(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|o| o["name"].as_str().unwrap().to_owned())
        .collect()
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn one_off_threads_need_org_membership_and_keep_project_permissions(pool: PgPool) {
    let api = Api::new(pool.clone());
    let db = Db::from(pool.clone());
    let (alice_id, alice) = user(&pool, "alice", None).await;
    let (bob_id, bob) = user(&pool, "bob", None).await;
    let (carol_id, carol) = user(&pool, "carol", None).await;
    let (_, outsider) = user(&pool, "outsider", None).await;
    let anastro_db::orgs::Created::Created(org) =
        anastro_db::orgs::create_org(&db, "team", alice_id)
            .await
            .unwrap()
    else {
        panic!("org not created")
    };
    anastro_db::orgs::set_org_member(&db, org.id, bob_id, "member", "test")
        .await
        .unwrap();
    anastro_db::orgs::set_org_member(&db, org.id, carol_id, "viewer", "test")
        .await
        .unwrap();
    let path = "/v1/orgs/team/one-off-project";
    assert_eq!(
        api.call(outsider, Method::POST, path, None).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        api.call(carol, Method::POST, path, None).await.0,
        StatusCode::FORBIDDEN
    );
    let (status, scope) = api.call(bob, Method::POST, path, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(scope["one_off_for"], bob_id.to_string());
    assert_eq!(scope["name"], "One-off threads");
    assert_eq!(api.call(bob, Method::POST, path, None).await.1, scope);
    let project = scope["id"].as_str().unwrap();
    let threads = format!("/v1/threads?project={project}");
    assert_eq!(api.get(bob, &threads).await, (StatusCode::OK, json!([])));
    assert_eq!(
        api.get(alice, &threads).await.0,
        StatusCode::OK,
        "org owners retain access"
    );
    assert_eq!(api.get(carol, &threads).await.0, StatusCode::FORBIDDEN);
    assert_eq!(api.get(outsider, &threads).await.0, StatusCode::FORBIDDEN);
    let (_, own_scope) = api.call(alice, Method::POST, path, None).await;
    assert_ne!(own_scope["id"], scope["id"]);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn orgs_and_their_members(pool: PgPool) {
    let api = Api::new(pool.clone());
    let (_, alice) = user(&pool, "alice", None).await;
    let (_, bob) = user(&pool, "bob", None).await;
    let (_, carol) = user(&pool, "carol", None).await;
    let (_, root) = user(&pool, "root", Some("cluster:admin")).await;

    let (status, orgs) = api.get(alice, "/v1/orgs").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(orgs[0]["name"], "alice");
    assert_eq!(orgs[0]["personal"], true);
    assert_eq!(orgs[0]["role"], "owner");

    let create = |name: &str| Some(json!({ "name": name }));
    assert_eq!(
        api.call(alice, Method::POST, "/v1/orgs", create("Not Valid"))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let (status, acme) = api
        .call(alice, Method::POST, "/v1/orgs", create("acme"))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(acme["role"], "owner");
    assert_eq!(
        api.call(bob, Method::POST, "/v1/orgs", create("acme"))
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        api.call(bob, Method::POST, "/v1/orgs", create("alice"))
            .await
            .0,
        StatusCode::CONFLICT,
        "personal orgs hold their names"
    );

    assert_eq!(api.get(bob, "/v1/orgs/acme").await.0, StatusCode::FORBIDDEN);
    assert_eq!(api.get(bob, "/v1/orgs/nope").await.0, StatusCode::NOT_FOUND);
    let (status, meta) = api.get(root, "/v1/orgs/acme").await;
    assert_eq!(status, StatusCode::OK, "cluster admins see org metadata");
    assert_eq!(meta["role"], Value::Null);
    let (_, all) = api.get(root, "/v1/cluster/orgs").await;
    assert!(names(&all).contains(&"acme".to_owned()));
    assert_eq!(
        api.get(alice, "/v1/cluster/orgs").await.0,
        StatusCode::FORBIDDEN
    );

    let role = |r: &str| Some(json!({ "role": r }));
    let (status, members) = api
        .call(
            alice,
            Method::PUT,
            "/v1/orgs/acme/members/bob",
            role("member"),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(names(&members), ["alice", "bob"]);
    assert_eq!(api.get(bob, "/v1/orgs/acme").await.1["role"], "member");
    assert_eq!(
        api.call(
            bob,
            Method::PUT,
            "/v1/orgs/acme/members/carol",
            role("viewer")
        )
        .await
        .0,
        StatusCode::FORBIDDEN,
        "members don't manage members"
    );
    api.call(
        alice,
        Method::PUT,
        "/v1/orgs/acme/members/bob",
        role("admin"),
    )
    .await;
    assert_eq!(
        api.call(
            bob,
            Method::PUT,
            "/v1/orgs/acme/members/carol",
            role("viewer")
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        api.call(
            bob,
            Method::PUT,
            "/v1/orgs/acme/members/carol",
            role("owner")
        )
        .await
        .0,
        StatusCode::FORBIDDEN,
        "only owners make owners"
    );
    assert_eq!(
        api.call(bob, Method::DELETE, "/v1/orgs/acme/members/alice", None)
            .await
            .0,
        StatusCode::FORBIDDEN,
        "only owners remove owners"
    );
    assert_eq!(
        api.call(alice, Method::POST, "/v1/orgs/acme/leave", None)
            .await
            .0,
        StatusCode::CONFLICT,
        "the last owner stays"
    );
    assert_eq!(
        api.call(
            alice,
            Method::PUT,
            "/v1/orgs/alice/members/bob",
            role("member")
        )
        .await
        .0,
        StatusCode::CONFLICT,
        "personal orgs are personal"
    );
    assert_eq!(
        api.call(carol, Method::POST, "/v1/orgs/acme/leave", None)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        api.get(carol, "/v1/orgs").await.1.as_array().unwrap().len(),
        1
    );

    assert_eq!(
        api.call(
            bob,
            Method::PATCH,
            "/v1/orgs/acme",
            Some(json!({ "name": "acme-corp" }))
        )
        .await
        .0,
        StatusCode::FORBIDDEN,
        "renaming takes an owner"
    );
    let (status, renamed) = api
        .call(
            alice,
            Method::PATCH,
            "/v1/orgs/acme",
            Some(json!({ "name": "acme-corp" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(renamed["name"], "acme-corp");
    assert_eq!(
        api.call(alice, Method::DELETE, "/v1/orgs/alice", None)
            .await
            .0,
        StatusCode::CONFLICT
    );
    // With workspaces, its KEK goes with it (§18.8).
    let acme: Uuid = sqlx::query_scalar("select id from auth.orgs where name = 'acme-corp'")
        .fetch_one(&pool)
        .await
        .unwrap();
    let lineage = Uuid::now_v7();
    for sql in [
        "insert into dwfs.orgs (org_id) values ($1)",
        "insert into dwfs.lineages (id, org_id) values ($2, $1)",
        "insert into dwfs.workspaces (id, org_id, lineage_id, name) values (gen_random_uuid(), $1, $2, 'ws')",
        "insert into keyd.org_keks (org_id, sealed, root_key_id) values ($1, '\\x01', '\\x02')",
    ] {
        sqlx::query(sql)
            .bind(acme)
            .bind(lineage)
            .execute(&pool)
            .await
            .unwrap();
    }
    assert_eq!(
        api.call(alice, Method::DELETE, "/v1/orgs/acme-corp", None)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    let (deleted, keks): (i64, i64) = sqlx::query_as(
        "select (select count(*) from dwfs.deleted_orgs where org_id = $1), \
                (select count(*) from keyd.org_keks where org_id = $1)",
    )
    .bind(acme)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((deleted, keks), (1, 0));
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn projects_and_their_members(pool: PgPool) {
    let api = Api::new(pool.clone());
    let (_, alice) = user(&pool, "alice", None).await;
    let (_, bob) = user(&pool, "bob", None).await;
    let (_, carol) = user(&pool, "carol", None).await;
    let (_, root) = user(&pool, "root", Some("cluster:admin")).await;
    api.call(
        alice,
        Method::POST,
        "/v1/orgs",
        Some(json!({ "name": "acme" })),
    )
    .await;
    let role = |r: &str| Some(json!({ "role": r }));
    api.call(
        alice,
        Method::PUT,
        "/v1/orgs/acme/members/bob",
        role("member"),
    )
    .await;

    let project = |org: &str, name: &str| Some(json!({ "org": org, "name": name }));
    assert_eq!(
        api.call(carol, Method::POST, "/v1/projects", project("acme", "api"))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        api.call(
            bob,
            Method::POST,
            "/v1/projects",
            Some(json!({ "name": "api" }))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST,
        "which org"
    );
    let (status, api_project) = api
        .call(bob, Method::POST, "/v1/projects", project("acme", "api"))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let id = api_project["id"].as_str().unwrap().to_owned();
    assert_eq!(
        api.call(bob, Method::POST, "/v1/projects", project("acme", "api"))
            .await
            .0,
        StatusCode::CONFLICT
    );
    api.call(alice, Method::POST, "/v1/projects", project("acme", "web"))
        .await;

    assert_eq!(
        names(&api.get(alice, "/v1/projects").await.1),
        ["api", "web"]
    );
    assert_eq!(names(&api.get(bob, "/v1/projects").await.1), ["api"]);
    assert!(names(&api.get(carol, "/v1/projects").await.1).is_empty());
    assert_eq!(
        names(&api.get(alice, "/v1/projects?org=alice").await.1),
        Vec::<String>::new()
    );
    let path = format!("/v1/projects/{id}");
    let members = format!("{path}/members");
    assert_eq!(api.get(carol, &path).await.0, StatusCode::FORBIDDEN);
    assert_eq!(
        api.get(root, &path).await.0,
        StatusCode::FORBIDDEN,
        "cluster roles grant nothing inside an org"
    );

    assert_eq!(
        api.call(
            bob,
            Method::PUT,
            &format!("{members}/carol"),
            role("viewer")
        )
        .await
        .0,
        StatusCode::CONFLICT,
        "project members are org members"
    );
    api.call(
        alice,
        Method::PUT,
        "/v1/orgs/acme/members/carol",
        role("viewer"),
    )
    .await;
    let (status, list) = api
        .call(
            bob,
            Method::PUT,
            &format!("{members}/carol"),
            role("viewer"),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(names(&list), ["bob", "carol"]);
    assert_eq!(api.get(carol, &path).await.0, StatusCode::OK);
    assert_eq!(
        api.call(carol, Method::DELETE, &path, None).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        api.call(
            carol,
            Method::PUT,
            &format!("{members}/carol"),
            role("owner")
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    // Org admins own every project in their org.
    assert_eq!(
        api.call(
            alice,
            Method::PATCH,
            &path,
            Some(json!({ "name": "api-server" }))
        )
        .await
        .1["name"],
        "api-server"
    );

    // Leaving the org leaves its projects.
    api.call(alice, Method::DELETE, "/v1/orgs/acme/members/carol", None)
        .await;
    assert_eq!(api.get(carol, &path).await.0, StatusCode::FORBIDDEN);
    assert_eq!(
        names(&api.get(bob, &members).await.1),
        ["bob"],
        "carol's project membership went with her org membership"
    );
    assert_eq!(
        api.call(bob, Method::DELETE, &path, None).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(api.get(bob, &path).await.0, StatusCode::NOT_FOUND);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn projects_keep_display_names_in_step_with_their_names(pool: PgPool) {
    let api = Api::new(pool.clone());
    let (_, alice) = user(&pool, "alice", None).await;
    api.call(
        alice,
        Method::POST,
        "/v1/orgs",
        Some(json!({ "name": "acme" })),
    )
    .await;

    let (status, p) = api
        .call(
            alice,
            Method::POST,
            "/v1/projects",
            Some(json!({ "org": "acme", "name": "my-docs", "display_name": " My Docs " })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        (&p["name"], &p["display_name"]),
        (&json!("my-docs"), &json!("My Docs"))
    );
    let path = format!("/v1/projects/{}", p["id"].as_str().unwrap());
    assert_eq!(api.get(alice, &path).await.1["display_name"], "My Docs");
    assert_eq!(
        api.get(alice, "/v1/projects").await.1[0]["display_name"],
        "My Docs"
    );

    let (status, p) = api
        .call(
            alice,
            Method::PATCH,
            &path,
            Some(json!({ "name": "handbook", "display_name": "The Handbook" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        (&p["name"], &p["display_name"]),
        (&json!("handbook"), &json!("The Handbook"))
    );

    let (_, p) = api
        .call(
            alice,
            Method::PATCH,
            &path,
            Some(json!({ "name": "guide" })),
        )
        .await;
    assert_eq!(
        (&p["name"], &p["display_name"]),
        (&json!("guide"), &json!("guide")),
        "a rename without a display name shows the new name"
    );

    let (_, p) = api
        .call(
            alice,
            Method::POST,
            "/v1/projects",
            Some(json!({ "org": "acme", "name": "api" })),
        )
        .await;
    assert_eq!(p["display_name"], "api");
    assert_eq!(
        api.call(
            alice,
            Method::POST,
            "/v1/projects",
            Some(json!({ "org": "acme", "name": "long", "display_name": "x".repeat(81) })),
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn service_accounts_act_with_api_keys(pool: PgPool) {
    let api = Api::new(pool.clone());
    let (_, alice) = user(&pool, "alice", None).await;
    let (_, bob) = user(&pool, "bob", None).await;
    api.call(
        alice,
        Method::POST,
        "/v1/orgs",
        Some(json!({ "name": "acme" })),
    )
    .await;
    let (_, project) = api
        .call(
            alice,
            Method::POST,
            "/v1/projects",
            Some(json!({ "org": "acme", "name": "api" })),
        )
        .await;
    let project = project["id"].as_str().unwrap().to_owned();
    let (status, sa) = api
        .call(
            alice,
            Method::POST,
            &format!("/v1/projects/{project}/service-accounts"),
            Some(json!({ "name": "ci", "role": "viewer" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let sa = sa["id"].as_str().unwrap().to_owned();
    let keys = format!("/v1/service-accounts/{sa}/api-keys");

    assert_eq!(
        api.call(
            bob,
            Method::POST,
            &keys,
            Some(key_body(json!({ "ttl_seconds": 600 })).0)
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        api.call(
            alice,
            Method::POST,
            &keys,
            Some(key_body(json!({ "ttl_seconds": 91 * 86400 })).0)
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let (body, ci) = key_body(json!({ "ttl_seconds": 600 }));
    let (status, _) = api.call(alice, Method::POST, &keys, Some(body)).await;
    assert_eq!(status, StatusCode::CREATED);

    let (_, me) = api.get(ci, "/v1/auth/whoami").await;
    assert_eq!(me["kind"], "service_account");
    assert_eq!(me["name"], "ci");
    assert_eq!(
        api.get(ci, &format!("/v1/projects/{project}")).await.0,
        StatusCode::OK
    );
    assert_eq!(names(&api.get(ci, "/v1/projects").await.1), ["api"]);
    assert_eq!(
        api.call(ci, Method::DELETE, &format!("/v1/projects/{project}"), None)
            .await
            .0,
        StatusCode::FORBIDDEN,
        "a viewer can't delete"
    );
    assert_eq!(
        api.call(
            ci,
            Method::POST,
            &keys,
            Some(key_body(json!({ "ttl_seconds": 600 })).0)
        )
        .await
        .0,
        StatusCode::FORBIDDEN,
        "a service account can't give itself keys"
    );
    assert_eq!(
        api.call(
            ci,
            Method::POST,
            "/v1/orgs",
            Some(json!({ "name": "ci-org" }))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let (_, stranger) = api
        .get(
            As::Device(SecretKey::generate().public()),
            "/v1/auth/whoami",
        )
        .await;
    assert_eq!(stranger["kind"], "anonymous");

    let (_, listed) = api.get(alice, "/v1/orgs/acme/service-accounts").await;
    assert_eq!(names(&listed), ["ci"]);
    assert_eq!(
        api.call(
            alice,
            Method::POST,
            &format!("/v1/service-accounts/{sa}/revoke-keys"),
            None
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(api.get(ci, "/v1/auth/whoami").await.1["kind"], "anonymous");
    assert_eq!(
        api.call(
            alice,
            Method::DELETE,
            &format!("/v1/service-accounts/{sa}"),
            None
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn service_account_credentials_respect_issuer_role_ceiling(pool: PgPool) {
    let api = Api::new(pool.clone());
    let db = Db::from(pool.clone());
    let (owner_id, owner) = user(&pool, "owner", None).await;
    let (admin_id, admin) = user(&pool, "admin", None).await;
    let (_, cluster_admin) = user(&pool, "cluster-admin", Some("cluster:admin")).await;
    let anastro_db::orgs::Created::Created(org) =
        anastro_db::orgs::create_org(&db, "ceiling", owner_id)
            .await
            .unwrap()
    else {
        panic!()
    };
    anastro_db::orgs::set_org_member(&db, org.id, admin_id, "admin", "test")
        .await
        .unwrap();
    let anastro_db::orgs::Created::Created(project) =
        anastro_db::orgs::create_project(&db, org.id, "app", None, Some(owner_id), "test")
            .await
            .unwrap()
    else {
        panic!()
    };

    let owner_sa = service_account(&db, org.id, None, "owner-bot", "owner", owner_id).await;
    let owner_api = format!("/v1/service-accounts/{}/api-keys", owner_sa.id);

    assert_eq!(
        api.call(
            admin,
            Method::POST,
            &owner_api,
            Some(key_body(json!({ "ttl_seconds": 600 })).0),
        )
        .await
        .0,
        StatusCode::FORBIDDEN,
        "an org admin cannot give an org owner an API key"
    );
    assert_eq!(
        api.call(
            admin,
            Method::POST,
            &owner_api,
            Some(key_body(json!({ "ttl_seconds": 600, "projects": [project.id] })).0),
        )
        .await
        .0,
        StatusCode::FORBIDDEN,
        "narrowing the owner key to a project cannot bypass the org-role ceiling"
    );
    assert_eq!(
        api.call(
            cluster_admin,
            Method::POST,
            &owner_api,
            Some(key_body(json!({ "ttl_seconds": 600 })).0)
        )
        .await
        .0,
        StatusCode::FORBIDDEN,
        "a cluster role alone grants no access inside an org"
    );

    let (status, owner_api_token) = api
        .call(
            owner,
            Method::POST,
            &owner_api,
            Some(key_body(json!({ "ttl_seconds": 600, "projects": [project.id] })).0),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let owner_api_token_id = owner_api_token["id"].as_str().unwrap();
    assert_eq!(
        api.call(
            admin,
            Method::DELETE,
            &format!("{owner_api}/{owner_api_token_id}"),
            None,
        )
        .await
        .0,
        StatusCode::FORBIDDEN,
        "an admin cannot rotate an owner's API key"
    );
    assert_eq!(
        api.call(
            admin,
            Method::POST,
            &format!("/v1/service-accounts/{}/revoke-keys", owner_sa.id),
            None,
        )
        .await
        .0,
        StatusCode::FORBIDDEN,
        "an admin cannot rotate an owner's credentials"
    );
    assert_eq!(
        api.call(
            owner,
            Method::DELETE,
            &format!("{owner_api}/{owner_api_token_id}"),
            None,
        )
        .await
        .0,
        StatusCode::NO_CONTENT,
        "the owner can rotate the owner's API key"
    );
    assert_eq!(
        api.call(
            owner,
            Method::POST,
            &format!("/v1/service-accounts/{}/revoke-keys", owner_sa.id),
            None,
        )
        .await
        .0,
        StatusCode::NO_CONTENT,
        "the owner can rotate all of the owner's credentials"
    );

    for (name, role) in [("admin-bot", "admin"), ("viewer-bot", "viewer")] {
        let sa = service_account(&db, org.id, None, name, role, owner_id).await;
        let api_tokens = format!("/v1/service-accounts/{}/api-keys", sa.id);
        let (status, api_token) = api
            .call(
                admin,
                Method::POST,
                &api_tokens,
                Some(key_body(json!({ "ttl_seconds": 600 })).0),
            )
            .await;
        assert_eq!(
            status,
            StatusCode::CREATED,
            "an admin can give a {role} account an API key"
        );
        if role == "admin" {
            assert_eq!(
                api.call(
                    admin,
                    Method::DELETE,
                    &format!("{api_tokens}/{}", api_token["id"].as_str().unwrap()),
                    None,
                )
                .await
                .0,
                StatusCode::NO_CONTENT,
                "an admin can rotate an equal-role account's API key"
            );
        }
    }

    let project_owner = service_account(
        &db,
        org.id,
        Some(project.id),
        "project-owner-bot",
        "owner",
        owner_id,
    )
    .await;
    let project_owner_keys = format!("/v1/service-accounts/{}/api-keys", project_owner.id);
    assert_eq!(
        api.call(
            admin,
            Method::POST,
            &project_owner_keys,
            Some(key_body(json!({ "ttl_seconds": 600 })).0)
        )
        .await
        .0,
        StatusCode::CREATED,
        "an org admin is an effective project owner"
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn changes_and_requests_are_audited(pool: PgPool) {
    let api = Api::new(pool.clone());
    let (_, alice) = user(&pool, "alice", None).await;
    let (bob_id, bob) = user(&pool, "bob", None).await;
    api.call(
        alice,
        Method::POST,
        "/v1/orgs",
        Some(json!({ "name": "acme" })),
    )
    .await;
    api.call(
        alice,
        Method::PUT,
        "/v1/orgs/acme/members/bob",
        Some(json!({ "role": "viewer" })),
    )
    .await;
    // Denied: bob is only a viewer.
    api.call(
        bob,
        Method::POST,
        "/v1/projects",
        Some(json!({ "org": "acme", "name": "x" })),
    )
    .await;

    assert_eq!(
        api.get(bob, "/v1/orgs/acme/audit").await.0,
        StatusCode::FORBIDDEN
    );
    let (status, events) = api.get(alice, "/v1/orgs/acme/audit").await;
    assert_eq!(status, StatusCode::OK);
    let events = events.as_array().unwrap();
    let added = events
        .iter()
        .find(|e| e["type"] == "org.member.added")
        .expect("membership change recorded");
    assert_eq!(added["payload"]["user"], bob_id.to_string());
    assert_eq!(added["payload"]["role"], "viewer");
    let denied = events
        .iter()
        .find(|e| e["type"] == "audit.request" && e["payload"]["action"] == "create_project")
        .expect("denial recorded");
    assert_eq!(denied["subject"], format!("user:{bob_id}"));
    assert_eq!(denied["payload"]["decision"], "deny");
    assert_eq!(denied["payload"]["credential"], "device_key");
    assert!(
        denied["payload"]["resource"]
            .as_str()
            .unwrap()
            .starts_with("org:")
    );
    assert!(denied["payload"]["request_id"].is_string());

    let (_, filtered) = api
        .get(alice, "/v1/orgs/acme/audit?action=org.member.added")
        .await;
    assert_eq!(filtered.as_array().unwrap().len(), 1);
}

/// Audit records say who a request was on behalf of, and the list filters
/// by it, by decision and by a time range (§18.7).
#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn audit_filters_by_acting_as_decision_and_time(pool: PgPool) {
    let api = Api::new(pool.clone());
    let (_, alice) = user(&pool, "alice", None).await;
    let (_, org) = api
        .call(
            alice,
            Method::POST,
            "/v1/orgs",
            Some(json!({ "name": "acme" })),
        )
        .await;
    let org = org["id"].as_str().unwrap().to_owned();
    let (carol, thread) = (Uuid::now_v7(), Uuid::now_v7());
    let mut conn = pool.acquire().await.unwrap();
    for (subject, decision, acting_as) in [
        (format!("thread:{thread}"), "allow", Some(carol)),
        (format!("thread:{thread}"), "deny", Some(carol)),
        ("user:someone".to_owned(), "allow", None),
    ] {
        anastro_db::emit_event(
            &mut *conn,
            "audit.request",
            &subject,
            json!({
                "action": "send_message", "decision": decision, "org": org,
                "acting_as": acting_as, "thread": thread,
            }),
        )
        .await
        .unwrap();
    }
    drop(conn);
    let list = |q: String| {
        let api = &api;
        async move {
            let (status, v) = api.get(alice, &format!("/v1/orgs/acme/audit?{q}")).await;
            assert_eq!(status, StatusCode::OK, "{v}");
            v.as_array().unwrap().clone()
        }
    };
    let mine = list(format!("acting_as={carol}&action=send_message")).await;
    assert_eq!(mine.len(), 2);
    assert!(
        mine.iter()
            .all(|e| e["payload"]["acting_as"] == carol.to_string())
    );
    let denied = list(format!("acting_as={carol}&decision=deny")).await;
    assert_eq!(denied.len(), 1);
    assert_eq!(denied[0]["payload"]["decision"], "deny");
    assert!(list("until=2000-01-01T00:00:00Z".into()).await.is_empty());
    assert_eq!(list("action=send_message".into()).await.len(), 3);
}

/// What the machines and threads APIs build on: a machine resolves to its
/// project and org, and project roles decide.
#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn machines_resolve_to_their_project(pool: PgPool) {
    let db = Db::from(pool.clone());
    let (alice, _) = user(&pool, "alice", None).await;
    let (bob, _) = user(&pool, "bob", None).await;
    let anastro_db::orgs::Created::Created(org) = anastro_db::orgs::create_org(&db, "acme", alice)
        .await
        .unwrap()
    else {
        panic!("not created");
    };
    let anastro_db::orgs::Created::Created(project) =
        anastro_db::orgs::create_project(&db, org.id, "api", None, Some(alice), "test")
            .await
            .unwrap()
    else {
        panic!("not created");
    };
    let anastro_db::machines::Created::Created(machine) = anastro_db::machines::create(
        &db,
        anastro_db::machines::NewMachine {
            capabilities: Vec::new(),
            id: uuid::Uuid::now_v7(),
            project_id: project.id,
            name: "m".into(),
            owner_id: alice,
            creator_kind: "user",
            creator_id: alice,
            thread_id: None,
            environment: anastro_agent_proto::Environment::Base,
            cpus: 1,
            memory_bytes: 1 << 30,
            disk_bytes: 1 << 30,
            env: Default::default(),
            tolerations: vec![],
            workspace: None,
            call: None,
        },
        "test",
    )
    .await
    .unwrap() else {
        panic!("not created");
    };
    let machine = machine.id;

    let found = resource::resolve(&db, Kind::Machine, &machine.to_string())
        .await
        .unwrap()
        .unwrap();
    assert_eq!((found.org, found.project), (org.id, Some(project.id)));
    assert_eq!(
        resource::resolve(&db, Kind::Machine, &Uuid::now_v7().to_string())
            .await
            .unwrap(),
        None
    );

    let as_user = |id| Principal::User {
        id,
        name: "u".into(),
        cluster_role: None,
        device: "d".into(),
        key: None,
    };
    let key = machine.to_string();
    let (_, access) =
        resource::require(&db, &as_user(alice), Kind::Machine, &key, "project:editor")
            .await
            .unwrap();
    assert_eq!(access.project.as_deref(), Some("owner"));
    let denied = resource::require(&db, &as_user(bob), Kind::Machine, &key, "project:viewer")
        .await
        .unwrap_err();
    assert_eq!(denied.status, StatusCode::FORBIDDEN);
    let missing = resource::require(
        &db,
        &as_user(alice),
        Kind::Machine,
        "nope",
        "project:viewer",
    )
    .await
    .unwrap_err();
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
}
