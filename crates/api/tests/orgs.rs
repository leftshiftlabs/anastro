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
enum As<'a> {
    Device(EndpointId),
    Token(&'a str),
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
}

/// A user with one device, and that device's key.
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

fn names(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|o| o["name"].as_str().unwrap().to_owned())
        .collect()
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
    assert_eq!(
        api.call(alice, Method::DELETE, "/v1/orgs/acme-corp", None)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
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
async fn service_accounts_use_short_lived_tokens(pool: PgPool) {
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
    let tokens = format!("/v1/service-accounts/{sa}/tokens");

    assert_eq!(
        api.call(bob, Method::POST, &tokens, Some(json!({})))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        api.call(
            alice,
            Method::POST,
            &tokens,
            Some(json!({ "ttl_seconds": 1 << 20 }))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let (status, minted) = api
        .call(
            alice,
            Method::POST,
            &tokens,
            Some(json!({ "ttl_seconds": 600 })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let token = minted["token"].as_str().unwrap().to_owned();
    let ci = As::Token(&token);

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
        api.call(ci, Method::POST, &tokens, Some(json!({}))).await.0,
        StatusCode::FORBIDDEN,
        "a service account can't mint itself tokens"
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
    assert_eq!(
        api.get(As::Token("anastro_sat_forged"), "/v1/auth/whoami")
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );

    let (_, listed) = api.get(alice, "/v1/orgs/acme/service-accounts").await;
    assert_eq!(names(&listed), ["ci"]);
    assert_eq!(
        api.call(
            alice,
            Method::POST,
            &format!("/v1/service-accounts/{sa}/revoke-tokens"),
            None
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        api.get(ci, "/v1/auth/whoami").await.0,
        StatusCode::UNAUTHORIZED
    );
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
        anastro_db::orgs::create_project(&db, org.id, "api", Some(alice), "test")
            .await
            .unwrap()
    else {
        panic!("not created");
    };
    let anastro_db::machines::Created::Created(machine) = anastro_db::machines::create(
        &db,
        anastro_db::machines::NewMachine {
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
        token: None,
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

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_projects_shared_notes(pool: PgPool) {
    let api = Api::new(pool.clone());
    let (_, alice) = user(&pool, "alice", None).await;
    let (_, bob) = user(&pool, "bob", None).await;
    let (_, carol) = user(&pool, "carol", None).await;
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
    for who in ["bob", "carol"] {
        let path = format!("/v1/orgs/acme/members/{who}");
        api.call(alice, Method::PUT, &path, Some(json!({ "role": "member" })))
            .await;
    }
    let notes = format!("/v1/projects/{}/notes", project["id"].as_str().unwrap());
    let members = format!("/v1/projects/{}/members", project["id"].as_str().unwrap());
    api.call(
        alice,
        Method::PUT,
        &format!("{members}/bob"),
        Some(json!({ "role": "editor" })),
    )
    .await;
    api.call(
        alice,
        Method::PUT,
        &format!("{members}/carol"),
        Some(json!({ "role": "viewer" })),
    )
    .await;
    let doc = |text: &str| json!({ "type": "doc", "content": [{ "type": "paragraph", "content": [{ "type": "text", "text": text }] }] });
    let save = |who, content: Value, version: i64| {
        let (api, notes) = (&api, notes.clone());
        async move {
            api.call(
                who,
                Method::PUT,
                &notes,
                Some(json!({ "content": content, "version": version })),
            )
            .await
        }
    };

    // None yet: an empty document at version 0.
    let (status, empty) = api.get(carol, &notes).await;
    assert_eq!(status, StatusCode::OK, "{empty}");
    assert_eq!(empty["version"], 0);
    assert_eq!(empty["content"], json!({ "type": "doc", "content": [] }));

    let (status, first) = save(alice, doc("deploy on fridays"), 0).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(
        (&first["version"], &first["updated_by"]),
        (&json!(1), &json!("alice"))
    );

    // Bob edited from version 1 too, but alice saved again first: refused, not lost.
    let (status, _) = save(alice, doc("never deploy on fridays"), 1).await;
    assert_eq!(status, StatusCode::OK);
    let (status, conflict) = save(bob, doc("bob's take"), 1).await;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
    assert_eq!(conflict["type"], "urn:anastro:problem:notes-changed");
    let (status, again) = save(bob, doc("never deploy on fridays, says bob"), 2).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(
        (&again["version"], &again["updated_by"]),
        (&json!(3), &json!("bob"))
    );
    let (_, now) = api.get(carol, &notes).await;
    assert_eq!(now["content"], doc("never deploy on fridays, says bob"));

    // A first save over notes someone made meanwhile is refused too.
    let (status, _) = save(bob, doc("from scratch"), 0).await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Viewers read; only editors write; what isn't a document is refused.
    assert_eq!(save(carol, doc("x"), 3).await.0, StatusCode::FORBIDDEN);
    assert_eq!(
        save(bob, json!({ "type": "paragraph" }), 3).await.0,
        StatusCode::BAD_REQUEST
    );
    let huge = doc(&"x".repeat(1 << 20));
    assert_eq!(save(bob, huge, 3).await.0, StatusCode::PAYLOAD_TOO_LARGE);
}
