//! The tunnel's hooks listener and redirect store (§11.5), on real Postgres:
//! the hooks hostname reaches nothing but its own routes, a provider's
//! redirect is kept for the client that started the flow and sends it back by
//! the kind the flow recorded, and only that client claims it, once.

use std::sync::Arc;

use anastro_api::cluster::integrations::{Integrations, PURPOSE};
use anastro_api::{AppState, ServeOptions, app, hooks};
use anastro_db::integrations::{NewRedirect, create_redirect};
use anastro_db::{Db, PgPool};
use anastro_integrations::seal::Kek;
use anastro_iroh_transport::{EndpointId, Peer, SecretKey};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;
use uuid::Uuid;

struct Cluster {
    db: Db,
    api: Router,
    hooks: Router,
    alice: (Uuid, EndpointId),
    bob: (Uuid, EndpointId),
    node_config: tempfile::TempPath,
}

async fn user(pool: &PgPool, name: &str) -> (Uuid, EndpointId) {
    let key = SecretKey::generate().public();
    let mut tx = pool.begin().await.unwrap();
    let id = anastro_db::auth::create_user(&mut tx, name, None)
        .await
        .unwrap();
    anastro_db::auth::add_device(&mut tx, id, &key.to_string(), name, None)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    (id, key)
}

impl Cluster {
    async fn new(pool: PgPool) -> Self {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let db = Db::from(pool.clone());
        let state = AppState {
            db: Some(db.clone()),
            integrations: Some(Arc::new(Integrations::new(Kek::generate(PURPOSE)))),
            ..Default::default()
        };
        let node_config = tempfile::NamedTempFile::new().unwrap().into_temp_path();
        Self {
            api: app(state.clone(), ServeOptions { ui_dir: None }),
            hooks: hooks::app(state, Some(node_config.to_path_buf())),
            alice: user(&pool, "alice").await,
            bob: user(&pool, "bob").await,
            db,
            node_config,
        }
    }

    async fn hook(
        &self,
        method: Method,
        uri: &str,
        source: &str,
    ) -> (StatusCode, Option<String>, String) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header("cf-connecting-ip", source)
            .body(Body::empty())
            .unwrap();
        let res = self.hooks.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let location = res
            .headers()
            .get(header::LOCATION)
            .map(|v| v.to_str().unwrap().to_owned());
        let body = res.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            location,
            String::from_utf8_lossy(&body).into_owned(),
        )
    }

    async fn claim(&self, who: EndpointId, state: &str, claim: &str) -> (StatusCode, Value) {
        self.claim_with(who, state, claim, None).await
    }

    async fn claim_with(
        &self,
        who: EndpointId,
        state: &str,
        claim: &str,
        verifier: Option<&str>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(Method::POST)
            .uri("/v1/redirects/claim")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "state": state, "claim": claim, "verifier": verifier }).to_string(),
            ))
            .unwrap();
        req.extensions_mut().insert(Peer(who));
        let res = self.api.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let body = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
    }

    async fn flow(&self, user: Uuid, client: &str, state: &str, claim: &str, ttl: time::Duration) {
        create_redirect(
            &self.db,
            &NewRedirect {
                state_hash: &Sha256::digest(state.as_bytes()),
                flow: "github",
                client,
                user,
                claim_hash: &Sha256::digest(claim.as_bytes()),
                ttl,
            },
        )
        .await
        .unwrap();
    }
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn the_hooks_hostname_reaches_only_its_own_routes(pool: PgPool) {
    let c = Cluster::new(pool).await;
    assert_eq!(c.hook(Method::GET, "/healthz", "a").await.0, StatusCode::OK);
    for (method, path) in [
        (Method::GET, "/v1/auth/whoami"),
        (Method::GET, "/api/openapi/cluster.json"),
        (Method::POST, "/mcp"),
        (Method::POST, "/v1/redirects/claim"),
        (Method::GET, "/v1/orgs"),
        (Method::GET, "/"),
    ] {
        let (status, ..) = c.hook(method.clone(), path, "a").await;
        assert!(
            status == StatusCode::NOT_FOUND || status == StatusCode::METHOD_NOT_ALLOWED,
            "{method} {path}: {status}"
        );
    }
    // No document until `cluster apply` delivers one with the config.
    assert_eq!(
        c.hook(Method::GET, "/.well-known/anastro", "a").await.0,
        StatusCode::NOT_FOUND
    );
    let wk = json!({ "document": "{}", "issued_at": 1, "signer": "aa", "signature": "bb" });
    std::fs::write(
        &c.node_config,
        json!({ "config": "", "issued_at": 1, "signer": "", "signature": "", "wellknown": wk })
            .to_string(),
    )
    .unwrap();
    let (status, _, body) = c.hook(Method::GET, "/.well-known/anastro", "a").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), wk);
    // Per source, by Cloudflare's CF-Connecting-IP.
    let mut limited = false;
    for _ in 0..301 {
        limited |=
            c.hook(Method::GET, "/healthz", "flood").await.0 == StatusCode::TOO_MANY_REQUESTS;
    }
    assert!(limited);
    assert_eq!(
        c.hook(Method::GET, "/healthz", "other").await.0,
        StatusCode::OK
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn redirects_go_back_to_the_client_that_started_them(pool: PgPool) {
    let c = Cluster::new(pool).await;
    let day = time::Duration::days(1);
    c.flow(c.alice.0, "desktop", "s-app", "k-app", day).await;
    c.flow(c.alice.0, "cli", "s-cli", "k-cli", day).await;

    // Before GitHub comes back, the claim waits.
    assert_eq!(
        c.claim(c.alice.1, "s-app", "k-app").await.0,
        StatusCode::ACCEPTED
    );

    // An app is sent back with the state only; the code stays in the store.
    let (status, location, _) = c
        .hook(
            Method::GET,
            "/v1/redirects/github?code=c0de&state=s-app",
            "a",
        )
        .await;
    assert_eq!(status, StatusCode::FOUND);
    // With the landing's one-time code, which only this browser's device gets.
    let location = location.unwrap();
    let app_code = location
        .strip_prefix("anastro://redirects/done?flow=github&state=s-app&verifier=")
        .unwrap_or_else(|| panic!("{location}"))
        .to_owned();
    // A terminal's page says so, whatever the URL claims to be, and shows
    // the code to type into anastroctl.
    let (status, location, body) = c
        .hook(
            Method::GET,
            "/v1/redirects/github?code=t3rm&state=s-cli&client=desktop",
            "a",
        )
        .await;
    assert_eq!((status, location), (StatusCode::OK, None));
    assert!(body.contains("terminal"), "{body}");
    let cli_code = body
        .split("anastroctl in your terminal: ")
        .nth(1)
        .and_then(|rest| rest.get(..9))
        .unwrap_or_else(|| panic!("{body}"))
        .to_owned();
    // The first redirect wins; unknown states and flows are refused.
    for uri in [
        "/v1/redirects/github?code=evil&state=s-app",
        "/v1/redirects/github?code=x&state=nobody",
        "/v1/redirects/connector?code=x&state=s-cli",
    ] {
        assert_eq!(
            c.hook(Method::GET, uri, "a").await.0,
            StatusCode::GONE,
            "{uri}"
        );
    }

    // Only its user, with its claim secret and the browser's code, once.
    assert_eq!(
        c.claim_with(c.bob.1, "s-app", "k-app", Some(&app_code))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        c.claim_with(c.alice.1, "s-app", "wrong", Some(&app_code))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        c.claim(c.alice.1, "s-app", "k-app").await.0,
        StatusCode::PRECONDITION_REQUIRED
    );
    let (status, body) = c
        .claim_with(c.alice.1, "s-app", "k-app", Some(&app_code))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["code"], "c0de");
    assert_eq!(
        c.claim_with(c.alice.1, "s-app", "k-app", Some(&app_code))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    // Typed however: case and dashes don't matter.
    let typed = cli_code.to_lowercase().replace('-', "");
    assert_eq!(
        c.claim_with(c.alice.1, "s-cli", "k-cli", Some(&typed))
            .await
            .1["code"],
        "t3rm"
    );

    // Someone who starts a flow and sends its link to another person's
    // browser gets the redirect, never its code; guessing spends it.
    c.flow(c.bob.0, "cli", "s-sent", "k-sent", day).await;
    let (status, _, _) = c
        .hook(
            Method::GET,
            "/v1/redirects/github?code=v1ct1m&state=s-sent",
            "a",
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        c.claim_with(c.bob.1, "s-sent", "k-sent", Some("0000-0000"))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        c.claim(c.bob.1, "s-sent", "k-sent").await.0,
        StatusCode::NOT_FOUND
    );

    // An expired flow takes no redirect.
    c.flow(
        c.alice.0,
        "ios",
        "s-old",
        "k-old",
        time::Duration::seconds(-1),
    )
    .await;
    assert_eq!(
        c.hook(Method::GET, "/v1/redirects/github?code=x&state=s-old", "a")
            .await
            .0,
        StatusCode::GONE
    );
}
