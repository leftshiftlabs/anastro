//! Passkeys, OIDC and step-up end to end, on real Postgres (`just test`): a
//! software authenticator (ES256, `none` attestation) and a fake OIDC issuer
//! (discovery, JWKS, token endpoint) on a local port.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use anastro_api::auth::access::{Access, AccessConfig};
use anastro_api::auth::oidc::{Provider, ProviderConfig};
use anastro_api::auth::web::WebAuth;
use anastro_api::{AppState, ServeOptions, app};
use anastro_db::{Db, PgPool};
use anastro_iroh_transport::{EndpointId, Peer, SecretKey};
use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use data_encoding::BASE64URL_NOPAD as B64;
use http_body_util::BodyExt;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::elliptic_curve::Generate;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

const HOST: &str = "ui.example.test";
const ORIGIN: &str = "https://ui.example.test";
const STEP_UP: &str = "urn:anastro:problem:step-up-required";

fn request_session_cookie(cookies: &str) -> Option<&str> {
    cookies
        .split(';')
        .map(str::trim)
        .find(|cookie| cookie.starts_with("anastro_session="))
}

struct Api {
    router: Router,
    bindings: Mutex<HashMap<String, String>>,
}

#[derive(Default)]
struct Call<'a> {
    peer: Option<EndpointId>,
    cookie: Option<&'a str>,
    host: Option<&'a str>,
    origin: Option<&'a str>,
    body: Option<Value>,
    access: Option<&'a str>,
    client: Option<SocketAddr>,
    forwarded_for: Option<&'a str>,
    bearer: Option<&'a str>,
    account_binding: Option<&'a str>,
    duplicate_account_binding: Option<&'a str>,
    omit_account_binding: bool,
    duplicate_origin: Option<&'a str>,
    omit_origin: bool,
}

impl Api {
    fn new(pool: PgPool, mut auth: WebAuth) -> Self {
        let _ = rustls::crypto::ring::default_provider().install_default();
        auth.ui_hostname.get_or_insert_with(|| HOST.to_owned());
        Self {
            router: app(
                AppState {
                    db: Some(pool.into()),
                    auth: Arc::new(auth),
                    ..Default::default()
                },
                ServeOptions { ui_dir: None },
            ),
            bindings: Mutex::new(HashMap::new()),
        }
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        c: Call<'_>,
    ) -> (StatusCode, HeaderMap, Value) {
        let automatic_binding = c
            .cookie
            .and_then(request_session_cookie)
            .and_then(|cookie| {
                (!c.omit_account_binding
                    && c.account_binding.is_none()
                    && !path.contains("anastro_account_binding"))
                .then(|| self.bindings.lock().unwrap().get(cookie).cloned())
                .flatten()
            });
        let mut req = Request::builder()
            .method(method.clone())
            .uri(path)
            .header(header::HOST, c.host.unwrap_or(HOST));
        if c.body.is_some() {
            req = req.header("content-type", "application/json");
        }
        if let Some(cookie) = c.cookie {
            req = req.header(header::COOKIE, cookie);
        }
        let origin = c
            .origin
            .or_else(|| (c.cookie.is_some() && !c.omit_origin).then_some(ORIGIN));
        if let Some(origin) = origin {
            req = req.header(header::ORIGIN, origin);
        }
        if let Some(origin) = c.duplicate_origin {
            req = req.header(header::ORIGIN, origin);
        }
        if let Some(token) = c.bearer {
            req = req.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        if let Some(assertion) = c.access {
            req = req.header("cf-access-jwt-assertion", assertion);
        }
        if let Some(forwarded_for) = c.forwarded_for {
            req = req.header("x-forwarded-for", forwarded_for);
        }
        if let Some(binding) = c.account_binding.or(automatic_binding.as_deref()) {
            req = req.header("x-anastro-account-binding", binding);
        }
        if let Some(binding) = c.duplicate_account_binding {
            req = req.header("x-anastro-account-binding", binding);
        }
        let mut req = req
            .body(c.body.map_or(Body::empty(), |b| Body::from(b.to_string())))
            .unwrap();
        if let Some(id) = c.peer {
            req.extensions_mut().insert(Peer(id));
        }
        if let Some(client) = c.client {
            req.extensions_mut().insert(ConnectInfo(client));
        }
        let res = self.router.clone().oneshot(req).await.unwrap();
        let (status, headers) = (res.status(), res.headers().clone());
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap_or_default();
        if method == Method::GET
            && path == "/v1/auth/whoami"
            && let (Some(cookie), Some(binding)) = (
                c.cookie.and_then(request_session_cookie),
                body["device"].as_str(),
            )
            && binding.starts_with("session:")
        {
            self.bindings
                .lock()
                .unwrap()
                .insert(cookie.to_owned(), binding.to_owned());
        }
        (status, headers, body)
    }

    async fn post(&self, path: &str, cookie: &str, body: Value) -> (StatusCode, HeaderMap, Value) {
        self.call(
            Method::POST,
            path,
            Call {
                cookie: Some(cookie),
                body: Some(body),
                ..Default::default()
            },
        )
        .await
    }

    /// A browser signed in by a code `device` approves.
    async fn device_code_session(&self, device: EndpointId) -> String {
        let (_, _, login) = self
            .call(
                Method::POST,
                "/v1/auth/web-logins",
                Call {
                    body: Some(json!({ "name": "Chrome on macOS" })),
                    ..Default::default()
                },
            )
            .await;
        let (status, ..) = self
            .call(
                Method::POST,
                "/v1/auth/web-logins/approve",
                Call {
                    peer: Some(device),
                    body: Some(json!({ "code": login["code"] })),
                    ..Default::default()
                },
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        let (_, headers, _) = self
            .call(
                Method::POST,
                "/v1/auth/web-logins/complete",
                Call {
                    body: Some(json!({ "secret": login["secret"] })),
                    ..Default::default()
                },
            )
            .await;
        let cookie = session_cookie(&headers).expect("a session cookie");
        let me = self.whoami(&cookie).await;
        assert!(
            me["device"]
                .as_str()
                .is_some_and(|device| device.starts_with("session:")),
            "{me}"
        );
        cookie
    }

    async fn whoami(&self, cookie: &str) -> Value {
        self.call(
            Method::GET,
            "/v1/auth/whoami",
            Call {
                cookie: Some(cookie),
                ..Default::default()
            },
        )
        .await
        .2
    }
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn web_sessions_require_exact_origin_and_loaded_session_binding(pool: PgPool) {
    let (device, _) = admin(&pool).await;
    let api = Api::new(pool.clone(), WebAuth::default());
    let stale_cookie = api.device_code_session(device).await;
    let stale_binding = api.whoami(&stale_cookie).await["device"]
        .as_str()
        .unwrap()
        .to_owned();
    let cookie = api.device_code_session(device).await;
    let binding = api.whoami(&cookie).await["device"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(stale_binding, binding);
    let forged = "session:00000000-0000-0000-0000-000000000000";

    // An exact replay of the origin and immutable binding succeeds.
    let (status, ..) = api
        .call(
            Method::POST,
            "/v1/orgs",
            Call {
                cookie: Some(&cookie),
                account_binding: Some(&binding),
                body: Some(json!({ "name": "exact-header-replay" })),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);

    let exact_query = format!("/v1/orgs?anastro_account_binding={binding}");
    let (status, ..) = api
        .call(
            Method::POST,
            &exact_query,
            Call {
                cookie: Some(&cookie),
                body: Some(json!({ "name": "exact-query-replay" })),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let orgs_before_attacks: i64 = sqlx::query_scalar("select count(*) from auth.orgs")
        .fetch_one(&pool)
        .await
        .unwrap();

    let origin_attacks = [
        ("missing-origin", None, true, None),
        ("http-origin", Some("http://ui.example.test"), false, None),
        (
            "default-port-origin",
            Some("https://ui.example.test:443"),
            false,
            None,
        ),
        (
            "punycode-origin",
            Some("https://xn--ui-9la.example.test"),
            false,
            None,
        ),
        (
            "mismatched-origin",
            Some("https://attacker.example.test"),
            false,
            None,
        ),
        ("malformed-origin", Some("https://["), false, None),
        (
            "combined-origin",
            Some("https://ui.example.test, https://ui.example.test"),
            false,
            None,
        ),
        ("duplicate-origin", Some(ORIGIN), false, Some(ORIGIN)),
    ];
    for (name, origin, omit_origin, duplicate_origin) in origin_attacks {
        let (status, _, problem) = api
            .call(
                Method::POST,
                "/v1/orgs",
                Call {
                    cookie: Some(&cookie),
                    origin,
                    omit_origin,
                    duplicate_origin,
                    account_binding: Some(&binding),
                    body: Some(json!({ "name": name })),
                    ..Default::default()
                },
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{name}: {problem}");
    }

    for (name, account_binding, duplicate_account_binding) in [
        ("missing-binding", None, None),
        ("stale-binding", Some(stale_binding.as_str()), None),
        ("forged-binding", Some(forged), None),
        (
            "combined-binding",
            Some(
                "session:00000000-0000-0000-0000-000000000000, session:00000000-0000-0000-0000-000000000000",
            ),
            None,
        ),
        ("malformed-binding", Some("session:not-a-uuid"), None),
        (
            "duplicate-binding",
            Some(binding.as_str()),
            Some(binding.as_str()),
        ),
    ] {
        let (status, _, problem) = api
            .call(
                Method::POST,
                "/v1/orgs",
                Call {
                    cookie: Some(&cookie),
                    account_binding,
                    duplicate_account_binding,
                    omit_account_binding: account_binding.is_none(),
                    body: Some(json!({ "name": name })),
                    ..Default::default()
                },
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{problem}");
        assert_eq!(problem["type"], "urn:anastro:problem:account-changed");
    }
    let duplicate_query =
        format!("/v1/orgs?anastro_account_binding={binding}&anastro_account_binding={binding}");
    let (status, _, problem) = api
        .call(
            Method::POST,
            &duplicate_query,
            Call {
                cookie: Some(&cookie),
                body: Some(json!({ "name": "duplicate-query-binding" })),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{problem}");

    let header_and_query = format!("/v1/orgs?anastro_account_binding={binding}");
    let (status, _, problem) = api
        .call(
            Method::POST,
            &header_and_query,
            Call {
                cookie: Some(&cookie),
                account_binding: Some(&binding),
                body: Some(json!({ "name": "header-and-query-binding" })),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{problem}");

    let orgs_after_attacks: i64 = sqlx::query_scalar("select count(*) from auth.orgs")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(orgs_after_attacks, orgs_before_attacks);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn whoami_is_the_only_unbound_web_session_bootstrap(pool: PgPool) {
    let (device, _) = admin(&pool).await;
    let api = Api::new(pool, WebAuth::default());
    let cookie = api.device_code_session(device).await;
    let binding = api.whoami(&cookie).await["device"]
        .as_str()
        .unwrap()
        .to_owned();

    let (status, _, me) = api
        .call(
            Method::GET,
            "/v1/auth/whoami",
            Call {
                cookie: Some(&cookie),
                omit_account_binding: true,
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{me}");
    assert_eq!(me["device"], binding);

    let (status, _, problem) = api
        .call(
            Method::GET,
            "/v1/auth/methods",
            Call {
                cookie: Some(&cookie),
                omit_account_binding: true,
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{problem}");

    let (status, _, problem) = api
        .call(
            Method::POST,
            "/v1/auth/sign-out",
            Call {
                cookie: Some(&cookie),
                omit_account_binding: true,
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{problem}");
    assert_eq!(api.whoami(&cookie).await["device"], binding);

    let (status, _, methods) = api
        .call(Method::GET, "/v1/auth/methods", Call::default())
        .await;
    assert_eq!(status, StatusCode::OK, "{methods}");

    let (status, ..) = api
        .call(
            Method::POST,
            "/v1/auth/sign-out",
            Call {
                cookie: Some(&cookie),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(api.whoami(&cookie).await["kind"], "anonymous");
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn bearer_and_enrolled_device_credentials_ignore_web_session_headers(pool: PgPool) {
    let (device, _) = admin(&pool).await;
    let api = Api::new(pool, WebAuth::default());
    let cookie = api.device_code_session(device).await;

    let (status, ..) = api
        .call(
            Method::POST,
            "/v1/orgs",
            Call {
                peer: Some(device),
                cookie: Some(&cookie),
                origin: Some("null"),
                omit_account_binding: true,
                body: Some(json!({ "name": "device-client" })),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, _, token) = api
        .call(
            Method::POST,
            "/v1/auth/tokens",
            Call {
                peer: Some(device),
                body: Some(json!({ "name": "test", "ttl_seconds": 3600 })),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{token}");
    let token = token["token"].as_str().unwrap();

    let (status, ..) = api
        .call(
            Method::POST,
            "/v1/orgs",
            Call {
                bearer: Some(token),
                cookie: Some(&cookie),
                origin: Some("null"),
                omit_account_binding: true,
                body: Some(json!({ "name": "bearer-client" })),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
}

/// `anastro_session=…` from a response's `Set-Cookie`s.
fn session_cookie(headers: &HeaderMap) -> Option<String> {
    cookie(headers, "anastro_session").filter(|c| !c.ends_with('='))
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn public_passkey_limits_have_one_error_and_ignore_spoofed_forwarding(pool: PgPool) {
    let api = Api::new(pool.clone(), WebAuth::default());
    let client: SocketAddr = "198.51.100.10:43000".parse().unwrap();
    let mut source_problem = None;
    for i in 0..=anastro_db::passkeys::MAX_PENDING_CHALLENGES_PER_SOURCE {
        let (status, _, body) = api
            .call(
                Method::POST,
                "/v1/auth/passkeys/sign-ins",
                Call {
                    client: Some(client),
                    forwarded_for: Some(if i % 2 == 0 {
                        "203.0.113.1"
                    } else {
                        "203.0.113.2"
                    }),
                    ..Default::default()
                },
            )
            .await;
        if i < anastro_db::passkeys::MAX_PENDING_CHALLENGES_PER_SOURCE {
            assert_eq!(
                status,
                StatusCode::OK,
                "legitimate burst request {i}: {body}"
            );
        } else {
            assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
            source_problem = Some(body);
        }
    }

    sqlx::query("delete from auth.webauthn_challenges")
        .execute(&pool)
        .await
        .unwrap();
    let public_cap = anastro_db::passkeys::MAX_PENDING_CHALLENGES
        - anastro_db::passkeys::RESERVED_PENDING_CHALLENGES;
    sqlx::query(
        "insert into auth.webauthn_challenges \
           (id, kind, rp_id, state, expires_at, source_hash) \
         select md5(('api-' || i)::text)::uuid, 'sign_in', 'localhost', '{}'::jsonb, \
                now() + interval '5 minutes', \
                decode(repeat(md5(('source-' || i)::text), 2), 'hex') \
         from generate_series(1, $1) i",
    )
    .bind(public_cap)
    .execute(&pool)
    .await
    .unwrap();
    let (status, _, global_problem) = api
        .call(
            Method::POST,
            "/v1/auth/passkeys/sign-ins",
            Call {
                client: Some("198.51.100.11:43001".parse().unwrap()),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(source_problem.unwrap(), global_problem);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn concurrent_passkey_api_starts_stop_exactly_at_the_public_cap(pool: PgPool) {
    let api = Api::new(pool.clone(), WebAuth::default());
    let public_cap = anastro_db::passkeys::MAX_PENDING_CHALLENGES
        - anastro_db::passkeys::RESERVED_PENDING_CHALLENGES;
    sqlx::query(
        "insert into auth.webauthn_challenges \
           (id, kind, rp_id, state, expires_at, source_hash) \
         select md5(('api-race-' || i)::text)::uuid, 'sign_in', 'localhost', '{}'::jsonb, \
                now() + interval '5 minutes', \
                decode(repeat(md5(('source-' || i)::text), 2), 'hex') \
         from generate_series(1, $1) i",
    )
    .bind(public_cap - 10)
    .execute(&pool)
    .await
    .unwrap();

    let calls = (0..32).map(|i| {
        let client = format!("198.51.100.{}:43000", i + 20).parse().unwrap();
        api.call(
            Method::POST,
            "/v1/auth/passkeys/sign-ins",
            Call {
                client: Some(client),
                ..Default::default()
            },
        )
    });
    let responses = futures::future::join_all(calls).await;
    assert_eq!(
        responses
            .iter()
            .filter(|(status, _, _)| *status == StatusCode::OK)
            .count(),
        10
    );
    assert_eq!(
        responses
            .iter()
            .filter(|(status, _, _)| *status == StatusCode::TOO_MANY_REQUESTS)
            .count(),
        22
    );
    let (stored,): (i64,) = sqlx::query_as(
        "select count(*) from auth.webauthn_challenges where kind = 'sign_in' and expires_at > now()",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored, public_cap);
}

fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.starts_with(&format!("{name}=")))
        .map(|v| v.split(';').next().unwrap().to_owned())
}

fn key() -> EndpointId {
    SecretKey::generate().public()
}

async fn admin(pool: &PgPool) -> (EndpointId, uuid::Uuid) {
    let db = Db::from(pool.clone());
    let device = key();
    anastro_db::auth::bootstrap_admin(&db, "admin", &device.to_string())
        .await
        .unwrap();
    let (id,): (uuid::Uuid,) = sqlx::query_as("select id from auth.users where name = 'admin'")
        .fetch_one(pool)
        .await
        .unwrap();
    (device, id)
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn loopback_hosts_cannot_issue_or_replay_browser_sessions(pool: PgPool) {
    let (device, _) = admin(&pool).await;
    let api = Api::new(pool, WebAuth::default());
    let random_host = "0123456789abcdef0123456789abcdef.anastro.localhost:7443";
    let random_origin = "http://0123456789abcdef0123456789abcdef.anastro.localhost:7443";

    let (status, _, me) = api
        .call(
            Method::GET,
            "/v1/auth/whoami",
            Call {
                peer: Some(device),
                host: Some("localhost:7443"),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::OK, "non-browser device API request");
    assert_eq!(me["name"], "admin");

    for host in [
        random_host,
        "anastro.localhost:7443",
        "0123456789abcdef0123456789abcdef.anastro.localhost.:7443",
        "%30%31%32%33%34%35%36%37%38%39abcdef0123456789abcdef.anastro.localhost:7443",
        "localhost:7443",
        "localhost.localdomain:7443",
        "127.0.0.1:7443",
        "[::1]:7443",
    ] {
        let (status, headers, _) = api
            .call(
                Method::POST,
                "/v1/auth/web-logins",
                Call {
                    host: Some(host),
                    body: Some(json!({ "name": "untrusted browser" })),
                    ..Default::default()
                },
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{host}");
        assert!(!headers.contains_key(header::SET_COOKIE), "{host}");
    }

    for origin in [None, Some(random_origin)] {
        let (status, headers, _) = api
            .call(
                Method::POST,
                "/v1/auth/passkeys/sign-ins",
                Call {
                    host: Some(random_host),
                    origin,
                    ..Default::default()
                },
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "direct: {origin:?}");
        assert!(!headers.contains_key(header::SET_COOKIE));
    }

    let (status, ..) = api
        .call(
            Method::POST,
            "/v1/auth/passkeys/sign-ins",
            Call {
                peer: Some(device),
                host: Some(random_host),
                origin: Some(random_origin),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::OK, "trusted device proxy origin");

    let (status, ..) = api
        .call(
            Method::POST,
            "/v1/auth/passkeys/sign-ins",
            Call {
                peer: Some(device),
                host: Some(random_host),
                origin: Some("http://0123456789abcdef0123456789abcdef.anastro.localhost:7444"),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "wrong proxy port");

    let (status, _, login) = api
        .call(
            Method::POST,
            "/v1/auth/web-logins",
            Call {
                peer: Some(device),
                host: Some(random_host),
                origin: Some(random_origin),
                body: Some(json!({ "name": "proxied browser" })),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "trusted proxy web login");
    let (status, ..) = api
        .call(
            Method::POST,
            "/v1/auth/web-logins/approve",
            Call {
                peer: Some(device),
                body: Some(json!({ "code": login["code"] })),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, headers, _) = api
        .call(
            Method::POST,
            "/v1/auth/web-logins/complete",
            Call {
                peer: Some(device),
                host: Some(random_host),
                origin: Some(random_origin),
                body: Some(json!({ "secret": login["secret"] })),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let set = headers[header::SET_COOKIE].to_str().unwrap();
    assert!(set.contains("HttpOnly") && set.contains("SameSite=Strict"));
    assert!(!set.contains("Secure"));
    assert!(!set.contains("Domain="));
    let local_cookie = session_cookie(&headers).expect("local upstream session cookie");

    for origin in [None, Some(random_origin)] {
        let (status, _, _) = api
            .call(
                Method::GET,
                "/v1/auth/whoami",
                Call {
                    cookie: Some(&local_cookie),
                    host: Some(random_host),
                    origin,
                    ..Default::default()
                },
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "raw replay: {origin:?}");
    }

    let cookie = api.device_code_session(device).await;
    let (status, _, me) = api
        .call(
            Method::GET,
            "/v1/auth/whoami",
            Call {
                cookie: Some(&cookie),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(me["name"], "admin");
}

async fn age_sessions(pool: &PgPool) {
    sqlx::query("update auth.web_sessions set auth_at = now() - interval '10 minutes'")
        .execute(pool)
        .await
        .unwrap();
}

// ---- A software authenticator: ES256, `none` attestation, discoverable. ----

fn cbor_head(major: u8, n: u64, out: &mut Vec<u8>) {
    let m = major << 5;
    match n {
        0..=23 => out.push(m | n as u8),
        24..=0xff => out.extend([m | 24, n as u8]),
        _ => {
            out.push(m | 25);
            out.extend((n as u16).to_be_bytes());
        }
    }
}

fn cbor_bytes(b: &[u8], out: &mut Vec<u8>) {
    cbor_head(2, b.len() as u64, out);
    out.extend(b);
}

fn cbor_text(s: &str, out: &mut Vec<u8>) {
    cbor_head(3, s.len() as u64, out);
    out.extend(s.as_bytes());
}

fn cbor_int(i: i64, out: &mut Vec<u8>) {
    if i >= 0 {
        cbor_head(0, i as u64, out);
    } else {
        cbor_head(1, (-1 - i) as u64, out);
    }
}

struct Authenticator {
    key: SigningKey,
    cred_id: Vec<u8>,
    user_handle: Vec<u8>,
    counter: u32,
}

impl Authenticator {
    fn new() -> Self {
        Self {
            key: SigningKey::generate(),
            cred_id: uuid::Uuid::new_v4().as_bytes().to_vec(),
            user_handle: Vec::new(),
            counter: 0,
        }
    }

    fn client_data(kind: &str, challenge: &Value, origin: &str) -> Vec<u8> {
        json!({ "type": kind, "challenge": challenge, "origin": origin, "crossOrigin": false })
            .to_string()
            .into_bytes()
    }

    /// `navigator.credentials.create`, as the UI sends it.
    fn create(&mut self, options: &Value, origin: &str) -> Value {
        let pk = &options["publicKey"];
        let rp_id = pk["rp"]["id"].as_str().unwrap();
        self.user_handle = B64
            .decode(pk["user"]["id"].as_str().unwrap().as_bytes())
            .unwrap();
        let point = self.key.verifying_key().to_sec1_point(false);
        let mut cose = Vec::new();
        cbor_head(5, 5, &mut cose);
        for (k, v) in [(1, 2), (3, -7), (-1, 1)] {
            cbor_int(k, &mut cose);
            cbor_int(v, &mut cose);
        }
        cbor_int(-2, &mut cose);
        cbor_bytes(point.x().unwrap(), &mut cose);
        cbor_int(-3, &mut cose);
        cbor_bytes(point.y().unwrap(), &mut cose);

        let mut auth_data = Sha256::digest(rp_id.as_bytes()).to_vec();
        auth_data.push(0x45); // UP, UV, AT
        auth_data.extend(self.counter.to_be_bytes());
        auth_data.extend([0u8; 16]);
        auth_data.extend((self.cred_id.len() as u16).to_be_bytes());
        auth_data.extend(&self.cred_id);
        auth_data.extend(cose);

        let mut att = Vec::new();
        cbor_head(5, 3, &mut att);
        cbor_text("fmt", &mut att);
        cbor_text("none", &mut att);
        cbor_text("attStmt", &mut att);
        cbor_head(5, 0, &mut att);
        cbor_text("authData", &mut att);
        cbor_bytes(&auth_data, &mut att);

        let cdj = Self::client_data("webauthn.create", &pk["challenge"], origin);
        json!({
            "id": B64.encode(&self.cred_id),
            "rawId": B64.encode(&self.cred_id),
            "type": "public-key",
            "response": {
                "attestationObject": B64.encode(&att),
                "clientDataJSON": B64.encode(&cdj),
            },
            "extensions": {},
        })
    }

    /// `navigator.credentials.get`.
    fn get(&mut self, options: &Value, origin: &str) -> Value {
        let pk = &options["publicKey"];
        let rp_id = pk["rpId"].as_str().unwrap();
        self.counter += 1;
        let mut auth_data = Sha256::digest(rp_id.as_bytes()).to_vec();
        auth_data.push(0x05); // UP, UV
        auth_data.extend(self.counter.to_be_bytes());
        let cdj = Self::client_data("webauthn.get", &pk["challenge"], origin);
        let mut signed = auth_data.clone();
        signed.extend(Sha256::digest(&cdj));
        let sig: Signature = self.key.sign(&signed);
        json!({
            "id": B64.encode(&self.cred_id),
            "rawId": B64.encode(&self.cred_id),
            "type": "public-key",
            "response": {
                "authenticatorData": B64.encode(&auth_data),
                "clientDataJSON": B64.encode(&cdj),
                "signature": B64.encode(sig.to_der().as_bytes()),
                "userHandle": B64.encode(&self.user_handle),
            },
            "extensions": {},
        })
    }
}

async fn register(
    api: &Api,
    cookie: Option<&str>,
    peer: Option<EndpointId>,
    a: &mut Authenticator,
    name: &str,
) -> (StatusCode, Value) {
    let (status, _, ch) = api
        .call(
            Method::POST,
            "/v1/auth/passkeys/registrations",
            Call {
                cookie,
                peer,
                ..Default::default()
            },
        )
        .await;
    if status != StatusCode::OK {
        return (status, ch);
    }
    let credential = a.create(&ch["options"], ORIGIN);
    let (status, _, body) = api
        .call(
            Method::POST,
            "/v1/auth/passkeys",
            Call {
                cookie,
                peer,
                body: Some(
                    json!({ "challenge": ch["challenge"], "name": name, "credential": credential }),
                ),
                ..Default::default()
            },
        )
        .await;
    (status, body)
}

/// Sign in with `a`, as a browser without a session.
async fn passkey_sign_in(
    api: &Api,
    a: &mut Authenticator,
    origin: &str,
) -> (StatusCode, HeaderMap, Value) {
    let (status, _, ch) = api
        .call(Method::POST, "/v1/auth/passkeys/sign-ins", Call::default())
        .await;
    assert_eq!(status, StatusCode::OK, "{ch}");
    assert!(ch["options"].get("mediation").is_none());
    let credential = a.get(&ch["options"], origin);
    api.call(
        Method::POST,
        "/v1/auth/passkeys/sign-ins/complete",
        Call {
            body: Some(json!({ "challenge": ch["challenge"], "credential": credential, "name": "Safari on iOS" })),
            ..Default::default()
        },
    )
    .await
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn passkeys_sign_in_and_step_up(pool: PgPool) {
    let (device, admin) = admin(&pool).await;
    let api = Api::new(pool.clone(), WebAuth::default());
    let cookie = api.device_code_session(device).await;

    // Freshly signed in by a device's code: a first passkey, discoverable,
    // for this hostname.
    let (status, _, ch) = api
        .post("/v1/auth/passkeys/registrations", &cookie, json!({}))
        .await;
    assert_eq!(status, StatusCode::OK, "{ch}");
    let pk = &ch["options"]["publicKey"];
    assert_eq!(pk["rp"]["id"], HOST);
    assert_eq!(pk["authenticatorSelection"]["residentKey"], "required");
    assert_eq!(pk["user"]["id"], B64.encode(admin.as_bytes()));
    let mut laptop = Authenticator::new();
    let credential = laptop.create(&ch["options"], ORIGIN);
    // Another origin's answer doesn't register.
    let mut stolen = credential.clone();
    stolen["response"]["clientDataJSON"] = json!(B64.encode(&Authenticator::client_data(
        "webauthn.create",
        &pk["challenge"],
        "https://evil.example.test"
    )));
    let (status, ..) = api
        .post(
            "/v1/auth/passkeys",
            &cookie,
            json!({ "challenge": ch["challenge"], "name": "x", "credential": stolen }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // ... and used the challenge up.
    let (status, ..) = api
        .post(
            "/v1/auth/passkeys",
            &cookie,
            json!({ "challenge": ch["challenge"], "name": "x", "credential": credential }),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, body) = register(&api, Some(&cookie), None, &mut laptop, "MacBook").await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["rp_id"], HOST);

    // Several per user, from a device too; the first is excluded from
    // registering twice.
    let (_, _, ch) = api
        .call(
            Method::POST,
            "/v1/auth/passkeys/registrations",
            Call {
                peer: Some(device),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(
        ch["options"]["publicKey"]["excludeCredentials"][0]["id"],
        B64.encode(&laptop.cred_id)
    );
    let mut phone = Authenticator::new();
    let (status, body) = register(&api, None, Some(device), &mut phone, "Phone").await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    // Passkeys work at the UI's hostname or localhost, nowhere else.
    let (status, _, problem) = api
        .call(
            Method::POST,
            "/v1/auth/passkeys/sign-ins",
            Call {
                host: Some("127.0.0.1:7443"),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{problem}");

    // Five minutes on, sensitive actions want a fresh passkey: a problem
    // the UI turns into a prompt.
    age_sessions(&pool).await;
    let (status, _, problem) = api
        .post(
            "/v1/auth/device-logins/approve",
            &cookie,
            json!({ "code": "KQ7-4MZ" }),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(problem["type"], STEP_UP, "{problem}");
    let (status, _, problem) = api
        .post("/v1/auth/passkeys/registrations", &cookie, json!({}))
        .await;
    assert_eq!(
        (status, &problem["type"]),
        (StatusCode::FORBIDDEN, &json!(STEP_UP))
    );
    // A device needs no step-up.
    let (status, ..) = api
        .call(
            Method::POST,
            "/v1/auth/device-logins/approve",
            Call {
                peer: Some(device),
                body: Some(json!({ "code": "KQ7-4MZ" })),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Re-authenticate with a passkey: only the user's own are offered, and
    // then the action goes through (to the handler: no such code).
    let (status, _, ch) = api
        .post("/v1/auth/passkeys/reauths", &cookie, json!({}))
        .await;
    assert_eq!(status, StatusCode::OK, "{ch}");
    let allowed = ch["options"]["publicKey"]["allowCredentials"]
        .as_array()
        .unwrap();
    assert_eq!(allowed.len(), 2);
    let credential = laptop.get(&ch["options"], ORIGIN);
    let (status, _, done) = api
        .post(
            "/v1/auth/passkeys/reauths/complete",
            &cookie,
            json!({ "challenge": ch["challenge"], "credential": credential }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{done}");
    let (status, ..) = api
        .post(
            "/v1/auth/device-logins/approve",
            &cookie,
            json!({ "code": "KQ7-4MZ" }),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Sign out, then in with the phone's passkey: no username, the passkey
    // says who.
    api.post("/v1/auth/sign-out", &cookie, json!({})).await;
    let (status, headers, signed_in) = passkey_sign_in(&api, &mut phone, ORIGIN).await;
    assert_eq!(status, StatusCode::OK, "{signed_in}");
    assert_eq!(signed_in["name"], "admin");
    let set = headers[header::SET_COOKIE].to_str().unwrap();
    assert!(
        set.contains("Path=/")
            && set.contains("HttpOnly")
            && set.contains("SameSite=Strict")
            && set.contains("Secure")
            && !set.contains("Domain="),
        "{set}"
    );
    let cookie = session_cookie(&headers).unwrap();
    assert_eq!(api.whoami(&cookie).await["name"], "admin");
    let (_, _, sessions) = api
        .call(
            Method::GET,
            "/v1/auth/sessions",
            Call {
                cookie: Some(&cookie),
                ..Default::default()
            },
        )
        .await;
    let current = sessions
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["current"] == true)
        .unwrap();
    assert_eq!(current["auth_method"], "passkey");
    assert_eq!(current["approved_by"], "passkey:Phone");
    assert_eq!(current["name"], "Safari on iOS");

    // A cloned authenticator (its counter behind) is refused; so is an
    // answer for another origin.
    phone.counter -= 1;
    let (status, ..) = passkey_sign_in(&api, &mut phone, ORIGIN).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    phone.counter += 5;
    let (status, ..) = passkey_sign_in(&api, &mut phone, "https://evil.example").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // A key nobody registered.
    let mut stranger = Authenticator::new();
    stranger.user_handle = admin.as_bytes().to_vec();
    let (status, ..) = passkey_sign_in(&api, &mut stranger, ORIGIN).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // List, rename, remove: signed in by a passkey just now, removing is allowed.
    let (_, _, list) = api
        .call(
            Method::GET,
            "/v1/auth/passkeys",
            Call {
                cookie: Some(&cookie),
                ..Default::default()
            },
        )
        .await;
    let list = list.as_array().unwrap();
    assert_eq!(list.len(), 2);
    assert!(
        list.iter()
            .any(|p| p["name"] == "Phone" && !p["last_used_at"].is_null())
    );
    let laptop_id = list.iter().find(|p| p["name"] == "MacBook").unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (status, ..) = api
        .call(
            Method::PATCH,
            &format!("/v1/auth/passkeys/{laptop_id}"),
            Call {
                cookie: Some(&cookie),
                body: Some(json!({ "name": "Work laptop" })),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, ..) = api
        .call(
            Method::DELETE,
            &format!("/v1/auth/passkeys/{laptop_id}"),
            Call {
                cookie: Some(&cookie),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, ..) = passkey_sign_in(&api, &mut laptop, ORIGIN).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "a removed passkey signs nobody in"
    );

    // A disabled user's passkeys sign nobody in.
    sqlx::query("update auth.users set disabled_at = now()")
        .execute(&pool)
        .await
        .unwrap();
    let (status, ..) = passkey_sign_in(&api, &mut phone, ORIGIN).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn passkeys_off(pool: PgPool) {
    let api = Api::new(
        pool,
        WebAuth {
            passkeys: false,
            ..Default::default()
        },
    );
    let (status, ..) = api
        .call(Method::POST, "/v1/auth/passkeys/sign-ins", Call::default())
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, _, methods) = api
        .call(Method::GET, "/v1/auth/methods", Call::default())
        .await;
    assert_eq!(
        methods,
        json!({ "passkeys": false, "oidc": [], "cloudflare_access": false })
    );
}

// ---- A fake OIDC issuer. ----

struct Pending {
    nonce: String,
    challenge: String,
    redirect_uri: String,
    claims: Value,
}

#[derive(Clone)]
struct Issuer {
    url: String,
    key: Arc<SigningKey>,
    pending: Arc<Mutex<HashMap<String, Pending>>>,
}

impl Issuer {
    async fn start() -> Self {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let issuer = Self {
            url,
            key: Arc::new(SigningKey::generate()),
            pending: Default::default(),
        };
        let i = issuer.clone();
        let app = Router::new()
            .route(
                "/.well-known/openid-configuration",
                axum::routing::get({
                    let i = i.clone();
                    move || async move {
                        axum::Json(json!({
                            "issuer": i.url,
                            "authorization_endpoint": format!("{}/authorize", i.url),
                            "token_endpoint": format!("{}/token", i.url),
                            "jwks_uri": format!("{}/jwks", i.url),
                            "response_types_supported": ["code"],
                            "subject_types_supported": ["public"],
                            "id_token_signing_alg_values_supported": ["ES256"],
                        }))
                    }
                }),
            )
            .route(
                "/jwks",
                axum::routing::get({
                    let i = i.clone();
                    move || async move {
                        let p = i.key.verifying_key().to_sec1_point(false);
                        axum::Json(json!({ "keys": [{
                            "kty": "EC", "crv": "P-256", "kid": "k1", "use": "sig", "alg": "ES256",
                            "x": B64.encode(p.x().unwrap()), "y": B64.encode(p.y().unwrap()),
                        }]}))
                    }
                }),
            )
            .route(
                "/token",
                axum::routing::post(move |headers: HeaderMap, body: String| {
                    let i = i.clone();
                    async move { i.token(&headers, &body) }
                }),
            );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        issuer
    }

    fn provider(&self, config: impl FnOnce(&mut ProviderConfig)) -> Arc<Provider> {
        let mut c = ProviderConfig {
            name: "fake".into(),
            issuer: self.url.clone(),
            client_id: "anastro".into(),
            client_secret: "s3cret".into(),
            allowed_domains: vec!["example.com".into()],
            org: Some("acme".into()),
            provision_role: Some("member".into()),
            group_claim: "groups".into(),
            role_mappings: vec![("admins".into(), "org:admin".into())],
            trust_email: false,
        };
        config(&mut c);
        Arc::new(Provider::new(c))
    }

    /// The user signs in at the provider: a code for the authorization
    /// request at `url`, whose ID token will carry `claims`.
    fn authorize(&self, url: &str, claims: Value) -> (String, String) {
        let url = url::Url::parse(url).unwrap();
        assert!(url.as_str().starts_with(&format!("{}/authorize", self.url)));
        let q: HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(q["response_type"], "code");
        assert_eq!(q["client_id"], "anastro");
        assert_eq!(q["code_challenge_method"], "S256");
        assert!(q["scope"].contains("openid") && q["scope"].contains("email"));
        let code = uuid::Uuid::new_v4().to_string();
        self.pending.lock().unwrap().insert(
            code.clone(),
            Pending {
                nonce: q["nonce"].clone(),
                challenge: q["code_challenge"].clone(),
                redirect_uri: q["redirect_uri"].clone(),
                claims,
            },
        );
        (q["state"].clone(), code)
    }

    fn token(&self, headers: &HeaderMap, body: &str) -> axum::response::Response {
        use axum::response::IntoResponse;
        let bad =
            |e: &str| (StatusCode::BAD_REQUEST, axum::Json(json!({ "error": e }))).into_response();
        let form: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
            .into_owned()
            .collect();
        let basic = format!("Basic {}", data_encoding::BASE64.encode(b"anastro:s3cret"));
        if headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            != Some(&basic)
        {
            return bad("invalid_client");
        }
        let Some(p) = self.pending.lock().unwrap().remove(&form["code"]) else {
            return bad("invalid_grant");
        };
        let verifier = form.get("code_verifier").cloned().unwrap_or_default();
        if B64.encode(&Sha256::digest(verifier.as_bytes())) != p.challenge
            || form["redirect_uri"] != p.redirect_uri
        {
            return bad("invalid_grant");
        }
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let mut claims = json!({
            "iss": self.url, "aud": "anastro", "iat": now, "exp": now + 300, "nonce": p.nonce,
        });
        for (k, v) in p.claims.as_object().unwrap() {
            claims[k] = v.clone();
        }
        let header = B64.encode(
            json!({ "alg": "ES256", "kid": "k1", "typ": "JWT" })
                .to_string()
                .as_bytes(),
        );
        let payload = B64.encode(claims.to_string().as_bytes());
        let input = format!("{header}.{payload}");
        let sig: Signature = self.key.sign(input.as_bytes());
        axum::Json(json!({
            "access_token": "at",
            "token_type": "Bearer",
            "expires_in": 300,
            "id_token": format!("{input}.{}", B64.encode(&sig.to_bytes())),
        }))
        .into_response()
    }
}

struct Flow {
    state: String,
    binding: String,
    url: String,
}

async fn start_oidc(api: &Api, path: &str, cookie: Option<&str>, return_to: &str) -> Flow {
    let (status, headers, body) = api
        .call(
            Method::POST,
            path,
            Call {
                cookie,
                body: Some(json!({ "name": "Firefox on Linux", "return_to": return_to })),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let set = headers[header::SET_COOKIE].to_str().unwrap();
    assert!(
        set.contains("SameSite=Lax")
            && set.contains("Path=/v1/auth/oidc/callback")
            && set.contains("HttpOnly")
            && set.contains("Secure")
            && !set.contains("Domain="),
        "{set}"
    );
    let url = body["url"].as_str().unwrap().to_owned();
    let state = url::Url::parse(&url)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == "state")
        .unwrap()
        .1
        .into_owned();
    Flow {
        state,
        binding: cookie_value(&headers, "anastro_oidc"),
        url,
    }
}

fn cookie_value(headers: &HeaderMap, name: &str) -> String {
    cookie(headers, name).unwrap()
}

/// The provider's redirect back, with the browser's binding cookie.
async fn callback(
    api: &Api,
    state: &str,
    code: &str,
    binding: Option<&str>,
) -> (String, HeaderMap) {
    let (status, headers, _) = api
        .call(
            Method::GET,
            &format!("/v1/auth/oidc/callback?state={state}&code={code}"),
            Call {
                cookie: binding,
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let to = headers[header::LOCATION].to_str().unwrap().to_owned();
    (to, headers)
}

async fn oidc_sign_in(api: &Api, issuer: &Issuer, claims: Value) -> (String, Option<String>) {
    oidc_sign_in_from(api, issuer, claims, None).await
}

/// An OIDC sign-in from a browser with `session`: the callback hands it to
/// the UI's finish, which sees (and replaces) that session.
async fn oidc_sign_in_from(
    api: &Api,
    issuer: &Issuer,
    claims: Value,
    session: Option<&str>,
) -> (String, Option<String>) {
    let flow = start_oidc(api, "/v1/auth/oidc/fake/sign-in", session, "/").await;
    let (_, code) = issuer.authorize(&flow.url, claims);
    let (to, headers) = callback(api, &flow.state, &code, Some(&flow.binding)).await;
    if to != "/sign-in/finish" {
        assert!(session_cookie(&headers).is_none());
        return (to, None);
    }
    oidc_finish(api, &headers, session).await
}

/// The UI's same-origin finish of a sign-in the callback handed off.
async fn oidc_finish(
    api: &Api,
    callback: &HeaderMap,
    session: Option<&str>,
) -> (String, Option<String>) {
    let set = callback
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap())
        .find(|v| v.starts_with("anastro_oidc_finish="))
        .expect("a finish cookie");
    assert!(
        set.contains("Path=/v1/auth/oidc/finish")
            && set.contains("SameSite=Lax")
            && set.contains("HttpOnly")
            && set.contains("Secure")
            && !set.contains("Domain="),
        "{set}"
    );
    assert!(
        session_cookie(callback).is_none(),
        "no session from the callback"
    );
    let finish = set.split(';').next().unwrap();
    let cookies = match session {
        Some(s) => format!("{s}; {finish}"),
        None => finish.to_owned(),
    };
    let (status, headers, body) = api
        .call(
            Method::POST,
            "/v1/auth/oidc/finish",
            Call {
                cookie: Some(&cookies),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // Once.
    let (again, ..) = api
        .call(
            Method::POST,
            "/v1/auth/oidc/finish",
            Call {
                cookie: Some(finish),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(again, StatusCode::NOT_FOUND);
    (
        body["return_to"].as_str().unwrap().to_owned(),
        session_cookie(&headers),
    )
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn oidc_sign_in_link_provision_and_step_up(pool: PgPool) {
    let (device, admin) = admin(&pool).await;
    let db = Db::from(pool.clone());
    anastro_db::orgs::create_org(&db, "acme", admin)
        .await
        .unwrap();
    let issuer = Issuer::start().await;
    let api = Api::new(
        pool.clone(),
        WebAuth {
            oidc: vec![issuer.provider(|_| {})],
            ..Default::default()
        },
    );
    let (_, _, methods) = api
        .call(Method::GET, "/v1/auth/methods", Call::default())
        .await;
    assert_eq!(methods["oidc"], json!([{ "name": "fake" }]));

    // A verified email in an allowed domain is provisioned, joins the
    // provider's org, and its groups raise its role there.
    let (to, cookie) = oidc_sign_in(
        &api,
        &issuer,
        json!({ "sub": "carol-1", "email": "Carol@Example.com", "email_verified": true, "name": "Carol", "groups": ["admins"] }),
    )
    .await;
    assert_eq!(to, "/");
    let cookie = cookie.expect("signed in");
    let me = api.whoami(&cookie).await;
    assert_eq!(me["name"], "Carol");
    let (role,): (String,) = sqlx::query_as(
        "select m.role from auth.org_members m join auth.orgs o on o.id = m.org_id \
         join auth.users u on u.id = m.user_id where o.name = 'acme' and u.name = 'Carol'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(role, "admin");
    let (email,): (Option<String>,) =
        sqlx::query_as("select email from auth.users where name = 'Carol'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(email.as_deref(), Some("carol@example.com"));
    // The same identity again is the same user.
    let (_, again) = oidc_sign_in(
        &api,
        &issuer,
        json!({ "sub": "carol-1", "email": "carol@example.com", "email_verified": true }),
    )
    .await;
    assert_eq!(api.whoami(&again.unwrap()).await["id"], me["id"]);

    // Nobody to sign in as: another domain, or an unverified email.
    for claims in [
        json!({ "sub": "bob", "email": "bob@other.com", "email_verified": true }),
        json!({ "sub": "eve", "email": "eve@example.com", "email_verified": false }),
    ] {
        let (to, cookie) = oidc_sign_in(&api, &issuer, claims).await;
        assert!(
            to.starts_with("/sign-in?auth_error=no+Anastro+user"),
            "{to}"
        );
        assert!(cookie.is_none());
    }
    let (users,): (i64,) = sqlx::query_as("select count(*) from auth.users")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(users, 2);

    // The callback needs the browser that started it, once.
    let flow = start_oidc(&api, "/v1/auth/oidc/fake/sign-in", None, "/").await;
    let (_, code) = issuer.authorize(&flow.url, json!({ "sub": "carol-1" }));
    let (to, headers) = callback(&api, &flow.state, &code, Some("anastro_oidc=someone-else")).await;
    assert!(to.starts_with("/sign-in?auth_error="), "{to}");
    assert!(session_cookie(&headers).is_none());
    let (to, _) = callback(&api, &flow.state, &code, Some(&flow.binding)).await;
    assert!(to.contains("expired"), "used up: {to}");

    // ID tokens must be for this client, unexpired, with our nonce.
    for bad in [
        json!({ "sub": "carol-1", "aud": "someone-else" }),
        json!({ "sub": "carol-1", "exp": 1 }),
        json!({ "sub": "carol-1", "nonce": "replayed" }),
        json!({ "sub": "carol-1", "iss": "https://evil.example" }),
    ] {
        let (to, cookie) = oidc_sign_in(&api, &issuer, bad.clone()).await;
        assert!(to.contains("auth_error=fake+didn"), "{bad}: {to}");
        assert!(cookie.is_none(), "{bad}");
    }
    // The token endpoint wants the PKCE verifier the start made.
    let flow = start_oidc(&api, "/v1/auth/oidc/fake/sign-in", None, "/").await;
    let (_, code) = issuer.authorize(&flow.url, json!({ "sub": "carol-1" }));
    issuer
        .pending
        .lock()
        .unwrap()
        .get_mut(&code)
        .unwrap()
        .challenge = "other".into();
    let (to, _) = callback(&api, &flow.state, &code, Some(&flow.binding)).await;
    assert!(to.contains("auth_error="), "{to}");

    // Only paths on the UI to return to.
    let (status, ..) = api
        .call(
            Method::POST,
            "/v1/auth/oidc/fake/sign-in",
            Call {
                body: Some(json!({ "return_to": "//evil.example" })),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // The admin, signed in by a device's code, links an identity at the
    // provider (no allowed email needed), then signs in with it.
    let session = api.device_code_session(device).await;
    let flow = start_oidc(&api, "/v1/auth/oidc/fake/link", Some(&session), "/settings").await;
    let (_, code) = issuer.authorize(
        &flow.url,
        json!({ "sub": "admin-gh", "email": "admin@elsewhere.org", "email_verified": true }),
    );
    let (to, _) = callback(&api, &flow.state, &code, Some(&flow.binding)).await;
    assert_eq!(to, "/settings");
    let (_, _, ids) = api
        .call(
            Method::GET,
            "/v1/auth/identities",
            Call {
                cookie: Some(&session),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(ids[0]["subject"], "admin-gh");
    let (_, signed_in) = oidc_sign_in(&api, &issuer, json!({ "sub": "admin-gh" })).await;
    let oidc_session = signed_in.unwrap();
    assert_eq!(api.whoami(&oidc_session).await["name"], "admin");
    // Carol's identity can't be linked to the admin.
    let flow = start_oidc(&api, "/v1/auth/oidc/fake/link", Some(&session), "/settings").await;
    let (_, code) = issuer.authorize(&flow.url, json!({ "sub": "carol-1" }));
    let (to, _) = callback(&api, &flow.state, &code, Some(&flow.binding)).await;
    assert!(
        to.starts_with("/settings?auth_error=that+fake+account+is+linked"),
        "{to}"
    );

    // Step-up: stale, the session re-authenticates with its linked identity
    // (not Carol's), and the sensitive action goes through.
    age_sessions(&pool).await;
    let approve = || {
        api.post(
            "/v1/auth/web-logins/approve",
            &session,
            json!({ "code": "KQ7-4MZ" }),
        )
    };
    let (status, _, problem) = approve().await;
    assert_eq!(
        (status, &problem["type"]),
        (StatusCode::FORBIDDEN, &json!(STEP_UP))
    );
    let flow = start_oidc(
        &api,
        "/v1/auth/oidc/fake/reauth",
        Some(&session),
        "/settings?x=1",
    )
    .await;
    let (_, code) = issuer.authorize(&flow.url, json!({ "sub": "carol-1" }));
    let (to, _) = callback(&api, &flow.state, &code, Some(&flow.binding)).await;
    assert!(
        to.starts_with("/settings?x=1&auth_error=that+fake+account+isn"),
        "{to}"
    );
    assert_eq!(approve().await.0, StatusCode::FORBIDDEN);
    let flow = start_oidc(
        &api,
        "/v1/auth/oidc/fake/reauth",
        Some(&session),
        "/settings",
    )
    .await;
    let (_, code) = issuer.authorize(&flow.url, json!({ "sub": "admin-gh" }));
    let (to, headers) = callback(&api, &flow.state, &code, Some(&flow.binding)).await;
    assert_eq!(to, "/settings");
    assert!(
        session_cookie(&headers).is_none(),
        "the same session, re-authenticated"
    );
    assert_eq!(approve().await.0, StatusCode::NOT_FOUND);

    // Unlinking (fresh, so allowed) stops it signing in.
    let id = ids[0]["id"].as_str().unwrap();
    let (status, ..) = api
        .call(
            Method::DELETE,
            &format!("/v1/auth/identities/{id}"),
            Call {
                cookie: Some(&session),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (to, _) = oidc_sign_in(&api, &issuer, json!({ "sub": "admin-gh" })).await;
    assert!(to.contains("no+Anastro+user"), "{to}");
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn oidc_without_allowed_domains_links_only(pool: PgPool) {
    admin(&pool).await;
    let issuer = Issuer::start().await;
    let api = Api::new(
        pool.clone(),
        WebAuth {
            oidc: vec![issuer.provider(|c| {
                c.allowed_domains.clear();
                c.provision_role = None;
            })],
            ..Default::default()
        },
    );
    sqlx::query("update auth.users set email = 'admin@example.com'")
        .execute(&pool)
        .await
        .unwrap();
    // Even the admin's own verified email doesn't sign them in: no domain is
    // trusted to vouch for it.
    let (to, cookie) = oidc_sign_in(
        &api,
        &issuer,
        json!({ "sub": "x", "email": "admin@example.com", "email_verified": true }),
    )
    .await;
    assert!(to.contains("no+Anastro+user"), "{to}");
    assert!(cookie.is_none());
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn oidc_links_by_verified_email(pool: PgPool) {
    admin(&pool).await;
    sqlx::query("update auth.users set email = 'admin@example.com'")
        .execute(&pool)
        .await
        .unwrap();
    let issuer = Issuer::start().await;
    let api = Api::new(
        pool.clone(),
        WebAuth {
            oidc: vec![issuer.provider(|c| c.provision_role = None)],
            ..Default::default()
        },
    );
    let (to, cookie) = oidc_sign_in(
        &api,
        &issuer,
        json!({ "sub": "admin-google", "email": "admin@example.com", "email_verified": true }),
    )
    .await;
    assert_eq!(to, "/");
    assert_eq!(api.whoami(&cookie.unwrap()).await["name"], "admin");
    let (n,): (i64,) = sqlx::query_as("select count(*) from auth.oidc_identities")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 1);
}

/// Use an invite or recovery link: register `a` with it, as a browser
/// without a session.
async fn enroll(
    api: &Api,
    token: &str,
    user_name: Option<&str>,
    a: &mut Authenticator,
) -> (StatusCode, HeaderMap, Value) {
    let (status, headers, ch) = api
        .call(
            Method::POST,
            "/v1/auth/enrollments/passkeys",
            Call {
                body: Some(json!({ "token": token, "user_name": user_name })),
                ..Default::default()
            },
        )
        .await;
    if status != StatusCode::OK {
        return (status, headers, ch);
    }
    let credential = a.create(&ch["options"], ORIGIN);
    api.call(
        Method::POST,
        "/v1/auth/enrollments/passkeys/complete",
        Call {
            body: Some(json!({
                "token": token, "challenge": ch["challenge"], "credential": credential,
                "name": "YubiKey", "user_name": user_name, "browser": "Edge on Windows",
            })),
            ..Default::default()
        },
    )
    .await
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn invites_and_recovery_links(pool: PgPool) {
    let (device, admin) = admin(&pool).await;
    let db = Db::from(pool.clone());
    let anastro_db::orgs::Created::Created(acme) = anastro_db::orgs::create_org(&db, "acme", admin)
        .await
        .unwrap()
    else {
        panic!()
    };
    anastro_db::orgs::create_project(&db, acme.id, "api", None, Some(admin), "test")
        .await
        .unwrap();
    let api = Api::new(pool.clone(), WebAuth::default());
    let as_device = |method, path: &str, body: Option<Value>| {
        let path = path.to_owned();
        let api = &api;
        async move {
            api.call(
                method,
                &path,
                Call {
                    peer: Some(device),
                    body,
                    ..Default::default()
                },
            )
            .await
        }
    };

    // An org admin invites by email, to the org and a project in it.
    let (status, _, invite) = as_device(
        Method::POST,
        "/v1/orgs/acme/invites",
        Some(json!({ "email": "Dana@Example.com", "project": "api" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{invite}");
    assert_eq!(
        (&invite["email"], &invite["role"], &invite["project_role"]),
        (
            &json!("dana@example.com"),
            &json!("member"),
            &json!("editor")
        )
    );
    let link = invite["link"].as_str().unwrap();
    let token = link.strip_prefix("/enroll#").unwrap();
    assert!(token.starts_with("anastro_en_"));
    let (_, _, pending) = as_device(Method::GET, "/v1/orgs/acme/invites", None).await;
    assert_eq!(pending[0]["link"], Value::Null, "the link is shown once");
    // From a web session it's a sensitive action.
    let session = api.device_code_session(device).await;
    age_sessions(&pool).await;
    let (status, _, problem) = api
        .post(
            "/v1/orgs/acme/invites",
            &session,
            json!({ "email": "x@example.com" }),
        )
        .await;
    assert_eq!(
        (status, &problem["type"]),
        (StatusCode::FORBIDDEN, &json!(STEP_UP))
    );
    // Personal orgs and existing users aren't invited.
    for (path, body) in [
        (
            "/v1/orgs/admin/invites",
            json!({ "email": "y@example.com" }),
        ),
        (
            "/v1/orgs/acme/invites",
            json!({ "email": "y@example.com", "role": "root" }),
        ),
        ("/v1/orgs/acme/invites", json!({ "email": "not an email" })),
    ] {
        let (status, _, body) = as_device(Method::POST, path, Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {body}");
    }

    // What the link is for, then a passkey with it: the user is made, in the
    // org and project, and signed in.
    let (status, _, info) = api
        .call(
            Method::POST,
            "/v1/auth/enrollments/lookup",
            Call {
                body: Some(json!({ "token": token })),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        (&info["kind"], &info["org"], &info["project"]),
        (&json!("invite"), &json!("acme"), &json!("api"))
    );
    let mut dana_key = Authenticator::new();
    let (status, ..) = enroll(&api, token, Some("admin"), &mut dana_key).await;
    assert_eq!(status, StatusCode::CONFLICT, "a name that's taken");
    let (status, headers, signed_in) = enroll(&api, token, Some("Dana"), &mut dana_key).await;
    assert_eq!(status, StatusCode::OK, "{signed_in}");
    assert_eq!(signed_in["name"], "Dana");
    let dana = session_cookie(&headers).unwrap();
    assert_eq!(api.whoami(&dana).await["name"], "Dana");
    let (org_role, project_role, email): (String, String, String) = sqlx::query_as(
        "select m.role, pm.role, u.email from auth.users u join auth.org_members m on m.user_id = u.id \
         join auth.orgs o on o.id = m.org_id and o.name = 'acme' join auth.project_members pm on pm.user_id = u.id \
         where u.name = 'Dana'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        (org_role.as_str(), project_role.as_str(), email.as_str()),
        ("member", "editor", "dana@example.com")
    );
    // Once.
    let (status, ..) = enroll(&api, token, Some("Dana2"), &mut Authenticator::new()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // Her passkey signs her in from then on.
    let (status, _, body) = passkey_sign_in(&api, &mut dana_key, ORIGIN).await;
    assert_eq!((status, &body["name"]), (StatusCode::OK, &json!("Dana")));
    // Owners invite owners; admins don't.
    let (status, _, owner) = as_device(
        Method::POST,
        "/v1/orgs/acme/invites",
        Some(json!({ "email": "olga@example.com", "role": "owner" })),
    )
    .await;
    assert_eq!(
        (status, &owner["role"]),
        (StatusCode::CREATED, &json!("owner"))
    );
    sqlx::query("update auth.org_members set role = 'admin' where user_id = (select id from auth.users where name = 'Dana')")
        .execute(&pool)
        .await
        .unwrap();
    let (status, _, body) = api
        .post(
            "/v1/orgs/acme/invites",
            &dana,
            json!({ "email": "pat@example.com", "role": "owner" }),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let owner_token = owner["link"]
        .as_str()
        .unwrap()
        .strip_prefix("/enroll#")
        .unwrap();
    let (status, headers, _) =
        enroll(&api, owner_token, Some("Olga"), &mut Authenticator::new()).await;
    assert_eq!(status, StatusCode::OK);
    let olga = session_cookie(&headers).unwrap();
    assert_eq!(api.whoami(&olga).await["name"], "Olga");
    let (_, _, members) = api
        .call(
            Method::GET,
            "/v1/orgs/acme/members",
            Call {
                cookie: Some(&olga),
                ..Default::default()
            },
        )
        .await;
    assert!(
        members
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["name"] == "Olga" && m["role"] == "owner"),
        "{members}"
    );
    // An email that's someone's isn't invited again.
    let (status, ..) = as_device(
        Method::POST,
        "/v1/orgs/acme/invites",
        Some(json!({ "email": "dana@example.com" })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Withdrawn invites are gone.
    let (_, _, other) = as_device(
        Method::POST,
        "/v1/orgs/acme/invites",
        Some(json!({ "email": "erin@example.com" })),
    )
    .await;
    let id = other["id"].as_str().unwrap();
    let (status, ..) =
        as_device(Method::DELETE, &format!("/v1/orgs/acme/invites/{id}"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let other_token = other["link"]
        .as_str()
        .unwrap()
        .strip_prefix("/enroll#")
        .unwrap();
    let (status, ..) = enroll(&api, other_token, None, &mut Authenticator::new()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Recovery: Olga manufactures shared membership by creating an org and
    // adding the admin. Owning that org does not let her recover the admin.
    let (status, _, trap) = api.post("/v1/orgs", &olga, json!({ "name": "trap" })).await;
    assert_eq!(status, StatusCode::CREATED, "{trap}");
    let (status, _, members) = api
        .call(
            Method::PUT,
            "/v1/orgs/trap/members/admin",
            Call {
                cookie: Some(&olga),
                body: Some(json!({ "role": "member" })),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{members}");
    let (status, _, _) = api
        .post("/v1/users/admin/recovery-links", &olga, json!({}))
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "manufactured membership grants no recovery authority"
    );
    let (status, _, _) = api
        .post("/v1/users/admin/recovery-links", &dana, json!({}))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // A non-admin link issued before the policy change is rejected when it is
    // consumed. It cannot turn the manufactured membership into an admin
    // session, and the victim keeps the cluster role.
    let olga_id: uuid::Uuid = sqlx::query_scalar("select id from auth.users where name = 'Olga'")
        .fetch_one(&pool)
        .await
        .unwrap();
    let legacy_id = uuid::Uuid::now_v7();
    let legacy = anastro_db::enrollments::recovery_link(&db, legacy_id, admin, Some(olga_id), None)
        .await
        .unwrap()
        .unwrap();
    let token = legacy.token;
    let (status, headers, _) = enroll(&api, &token, None, &mut Authenticator::new()).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "stale non-admin-issued link is invalid"
    );
    assert!(session_cookie(&headers).is_none());
    assert_eq!(
        roles(&pool, "admin").await.1.as_deref(),
        Some("cluster:admin")
    );

    // Deleting an old link's issuer sets issued_by to null. That must not make
    // the link look like one created by the operator bundle.
    let orphaned = anastro_db::enrollments::recovery_link(
        &db,
        uuid::Uuid::now_v7(),
        admin,
        Some(olga_id),
        None,
    )
    .await
    .unwrap()
    .unwrap();
    sqlx::query("update auth.enrollments set issued_by = null where id = $1")
        .bind(orphaned.id)
        .execute(&pool)
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    assert_eq!(
        anastro_db::enrollments::use_link(&mut tx, orphaned.id, None)
            .await
            .unwrap(),
        anastro_db::enrollments::Use::Gone
    );
    tx.rollback().await.unwrap();

    sqlx::query("update auth.users set cluster_role = 'cluster:operator' where name = 'Dana'")
        .execute(&pool)
        .await
        .unwrap();
    let (status, _, recovery) =
        as_device(Method::POST, "/v1/users/Dana/recovery-links", None).await;
    assert_eq!(status, StatusCode::CREATED, "{recovery}");
    let token = recovery["link"]
        .as_str()
        .unwrap()
        .strip_prefix("/enroll#")
        .unwrap();
    let mut new_key = Authenticator::new();
    let (status, headers, body) = enroll(&api, token, None, &mut new_key).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        roles(&pool, "Dana").await.1.as_deref(),
        Some("cluster:operator"),
        "recovery retains existing roles"
    );
    assert_eq!(
        api.whoami(&session_cookie(&headers).unwrap()).await["name"],
        "Dana"
    );
    let (n,): (i64,) = sqlx::query_as("select count(*) from auth.passkeys p join auth.users u on u.id = p.user_id where u.name = 'Dana'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 2);
    let (status, ..) = enroll(&api, token, None, &mut Authenticator::new()).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "once");

    // Operator-bundle recovery has no user issuer. Its audit event preserves
    // that distinct authority and lets the cluster admin recover.
    let operator = anastro_db::enrollments::recovery_link(
        &db,
        uuid::Uuid::now_v7(),
        admin,
        None,
        Some("operator_bundle"),
    )
    .await
    .unwrap()
    .unwrap();
    let (status, headers, body) =
        enroll(&api, &operator.token, None, &mut Authenticator::new()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        api.whoami(&session_cookie(&headers).unwrap()).await["name"],
        "admin"
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn oidc_sign_in_again_replaces_the_session(pool: PgPool) {
    let (_, admin) = admin(&pool).await;
    anastro_db::orgs::create_org(&Db::from(pool.clone()), "acme", admin)
        .await
        .unwrap();
    let issuer = Issuer::start().await;
    let api = Api::new(
        pool.clone(),
        WebAuth {
            oidc: vec![issuer.provider(|_| {})],
            ..Default::default()
        },
    );
    let carol = json!({ "sub": "carol-1", "email": "carol@example.com", "email_verified": true });
    let (_, first) = oidc_sign_in(&api, &issuer, carol.clone()).await;
    let first = first.unwrap();
    assert_eq!(api.whoami(&first).await["kind"], "user");
    // The finish sees the browser's session, which the callback can't, and
    // revokes it.
    let (to, second) = oidc_sign_in_from(&api, &issuer, carol, Some(&first)).await;
    assert_eq!(to, "/");
    assert_eq!(
        api.whoami(&second.unwrap()).await["name"],
        "carol@example.com"
    );
    assert_eq!(api.whoami(&first).await["kind"], "anonymous");
    // Without a handed-off sign-in, nothing to finish.
    let (status, ..) = api
        .call(
            Method::POST,
            "/v1/auth/oidc/finish",
            Call {
                cookie: Some("anastro_oidc_finish=x"),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

async fn roles(pool: &PgPool, name: &str) -> (Option<String>, Option<String>) {
    sqlx::query_as(
        "select (select m.role from auth.org_members m join auth.orgs o on o.id = m.org_id \
                 where o.name = 'acme' and m.user_id = u.id), u.cluster_role \
         from auth.users u where u.name = $1",
    )
    .bind(name)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn mapped_roles_follow_the_groups(pool: PgPool) {
    let (_, admin) = admin(&pool).await;
    let db = Db::from(pool.clone());
    anastro_db::orgs::create_org(&db, "acme", admin)
        .await
        .unwrap();
    let issuer = Issuer::start().await;
    let api = Api::new(
        pool.clone(),
        WebAuth {
            oidc: vec![issuer.provider(|c| {
                c.role_mappings = vec![
                    ("admins".into(), "org:admin".into()),
                    ("ops".into(), "cluster:operator".into()),
                ];
            })],
            ..Default::default()
        },
    );
    let carol = |groups: Value| {
        json!({ "sub": "carol-1", "email": "carol@example.com", "email_verified": true,
                "name": "Carol", "groups": groups })
    };
    let sign_in = |claims: Value| oidc_sign_in(&api, &issuer, claims);
    sign_in(carol(json!(["admins", "ops"]))).await;
    assert_eq!(
        roles(&pool, "Carol").await,
        (Some("admin".into()), Some("cluster:operator".into()))
    );
    // Out of both groups: back to what she had, the provisioned role and none.
    sign_in(carol(json!([]))).await;
    assert_eq!(roles(&pool, "Carol").await, (Some("member".into()), None));
    // A role someone gave her since is hers to keep.
    sign_in(carol(json!(["admins"]))).await;
    sqlx::query("update auth.org_members set role = 'owner' where user_id = (select id from auth.users where name = 'Carol')")
        .execute(&pool)
        .await
        .unwrap();
    sign_in(carol(json!([]))).await;
    assert_eq!(roles(&pool, "Carol").await, (Some("owner".into()), None));

    // A user the mapping made a member leaves with the group, projects too.
    let mut tx = pool.begin().await.unwrap();
    let dave = anastro_db::auth::create_user(&mut tx, "dave", None)
        .await
        .unwrap();
    sqlx::query("update auth.users set email = 'dave@example.com' where id = $1")
        .bind(dave)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let dave_claims = |groups: Value| json!({ "sub": "dave-1", "email": "dave@example.com", "email_verified": true, "groups": groups });
    sign_in(dave_claims(json!(["admins"]))).await;
    assert_eq!(roles(&pool, "dave").await.0.as_deref(), Some("admin"));
    sign_in(dave_claims(json!([]))).await;
    assert_eq!(roles(&pool, "dave").await.0, None);
    // The last cluster admin isn't lowered by a mapping.
    sqlx::query("update auth.users set cluster_role = null where name = 'admin'")
        .execute(&pool)
        .await
        .unwrap();
    let api = Api::new(
        pool.clone(),
        WebAuth {
            oidc: vec![issuer.provider(|c| {
                c.role_mappings = vec![("root".into(), "cluster:admin".into())];
            })],
            ..Default::default()
        },
    );
    oidc_sign_in(&api, &issuer, dave_claims(json!(["root"]))).await;
    assert_eq!(
        roles(&pool, "dave").await.1.as_deref(),
        Some("cluster:admin")
    );
    oidc_sign_in(&api, &issuer, dave_claims(json!([]))).await;
    assert_eq!(
        roles(&pool, "dave").await.1.as_deref(),
        Some("cluster:admin"),
        "the only cluster admin"
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn providers_may_vouch_for_unmarked_emails(pool: PgPool) {
    let (_, admin) = admin(&pool).await;
    anastro_db::orgs::create_org(&Db::from(pool.clone()), "acme", admin)
        .await
        .unwrap();
    let issuer = Issuer::start().await;
    let erin = json!({ "sub": "erin-1", "email": "erin@example.com" });
    let strict = Api::new(
        pool.clone(),
        WebAuth {
            oidc: vec![issuer.provider(|_| {})],
            ..Default::default()
        },
    );
    let (to, _) = oidc_sign_in(&strict, &issuer, erin.clone()).await;
    assert!(to.contains("no+Anastro+user"), "{to}");
    let trusting = Api::new(
        pool.clone(),
        WebAuth {
            oidc: vec![issuer.provider(|c| c.trust_email = true)],
            ..Default::default()
        },
    );
    let (to, _) = oidc_sign_in(
        &trusting,
        &issuer,
        json!({ "sub": "eve-1", "email": "eve@example.com", "email_verified": false }),
    )
    .await;
    assert!(to.contains("no+Anastro+user"), "false is still false: {to}");
    let (to, cookie) = oidc_sign_in(&trusting, &issuer, erin).await;
    assert_eq!(to, "/");
    assert_eq!(
        trusting.whoami(&cookie.unwrap()).await["name"],
        "erin@example.com"
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn invites_accepted_with_oidc(pool: PgPool) {
    let (device, admin) = admin(&pool).await;
    let db = Db::from(pool.clone());
    anastro_db::orgs::create_org(&db, "acme", admin)
        .await
        .unwrap();
    let issuer = Issuer::start().await;
    // No allowed domains: only an invite brings someone in.
    let api = Api::new(
        pool.clone(),
        WebAuth {
            oidc: vec![issuer.provider(|c| {
                c.allowed_domains.clear();
                c.provision_role = None;
            })],
            ..Default::default()
        },
    );
    let invite = |email: &str| {
        let api = &api;
        let email = email.to_owned();
        async move {
            let (status, _, invite) = api
                .call(
                    Method::POST,
                    "/v1/orgs/acme/invites",
                    Call {
                        peer: Some(device),
                        body: Some(json!({ "email": email, "role": "viewer" })),
                        ..Default::default()
                    },
                )
                .await;
            assert_eq!(status, StatusCode::CREATED, "{invite}");
            invite["link"]
                .as_str()
                .unwrap()
                .strip_prefix("/enroll#")
                .unwrap()
                .to_owned()
        }
    };
    let accept = |token: String, sub: &'static str, name: &'static str| {
        let (api, issuer) = (&api, &issuer);
        async move {
            let (status, headers, body) = api
                .call(
                    Method::POST,
                    "/v1/auth/enrollments/oidc",
                    Call {
                        body: Some(json!({ "token": token, "provider": "fake", "user_name": name, "name": "Safari" })),
                        ..Default::default()
                    },
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let url = body["url"].as_str().unwrap();
            let state = url::Url::parse(url)
                .unwrap()
                .query_pairs()
                .find(|(k, _)| k == "state")
                .unwrap()
                .1
                .into_owned();
            let (_, code) = issuer.authorize(
                url,
                json!({ "sub": sub, "email": "fay@corp.example", "email_verified": true }),
            );
            let binding = cookie_value(&headers, "anastro_oidc");
            callback(api, &state, &code, Some(&binding)).await
        }
    };

    let token = invite("fay@example.com").await;
    let (to, headers) = accept(token.clone(), "fay-1", "Fay").await;
    assert_eq!(to, "/sign-in/finish");
    let (to, cookie) = oidc_finish(&api, &headers, None).await;
    assert_eq!(to, "/");
    let me = api.whoami(&cookie.unwrap()).await;
    assert_eq!(me["name"], "Fay");
    let (role, email): (String, String) = sqlx::query_as(
        "select m.role, u.email from auth.users u join auth.org_members m on m.user_id = u.id \
         join auth.orgs o on o.id = m.org_id and o.name = 'acme' where u.name = 'Fay'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        (role.as_str(), email.as_str()),
        ("viewer", "fay@example.com")
    );
    // The identity signs her in from then on.
    let (_, again) = oidc_sign_in(&api, &issuer, json!({ "sub": "fay-1" })).await;
    assert_eq!(api.whoami(&again.unwrap()).await["id"], me["id"]);
    // Once.
    let (status, ..) = api
        .call(
            Method::POST,
            "/v1/auth/enrollments/oidc",
            Call {
                body: Some(json!({ "token": token, "provider": "fake" })),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // An identity that signs someone in already accepts nothing.
    let (to, headers) = accept(invite("gus@example.com").await, "fay-1", "Gus").await;
    assert!(
        to.starts_with("/enroll?auth_error=that+fake+account+signs+in"),
        "{to}"
    );
    assert!(session_cookie(&headers).is_none());
    // Recovery links register passkeys.
    let (_, _, link) = api
        .call(
            Method::POST,
            "/v1/users/Fay/recovery-links",
            Call {
                peer: Some(device),
                ..Default::default()
            },
        )
        .await;
    let recovery = link["link"]
        .as_str()
        .unwrap()
        .strip_prefix("/enroll#")
        .unwrap();
    let (status, ..) = api
        .call(
            Method::POST,
            "/v1/auth/enrollments/oidc",
            Call {
                body: Some(json!({ "token": recovery, "provider": "fake" })),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

// ---- A fake Cloudflare Access team. ----

struct AccessTeam {
    url: String,
    key: Arc<rsa::PrivateKey>,
}

impl AccessTeam {
    async fn start() -> Self {
        use rsa::traits::PublicKeyParts;
        let _ = rustls::crypto::ring::default_provider().install_default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let key = Arc::new(rsa::PrivateKey::new(&mut rand::rng(), 1024).unwrap());
        let (n, e) = (key.n_bytes(), key.e_bytes());
        let app = Router::new().route(
            "/cdn-cgi/access/certs",
            axum::routing::get(move || async move {
                axum::Json(json!({ "keys": [{
                    "kty": "RSA", "kid": "k1", "use": "sig", "alg": "RS256",
                    "n": B64.encode(&n), "e": B64.encode(&e),
                }]}))
            }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { url, key }
    }

    fn access(&self) -> Arc<Access> {
        Arc::new(Access::new(AccessConfig {
            issuer: self.url.clone(),
            audience: "aud-tag".into(),
        }))
    }

    /// An assertion with `claims` over the defaults, signed by `key`.
    fn assertion(&self, claims: Value, key: Option<&rsa::PrivateKey>) -> String {
        use rsa::signature::{SignatureEncoding, Signer};
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let mut c = json!({
            "iss": self.url, "aud": ["aud-tag"], "iat": now, "nbf": now, "exp": now + 300,
            "sub": "cf-1", "email": "Admin@Example.com", "type": "app",
        });
        for (k, v) in claims.as_object().unwrap() {
            c[k] = v.clone();
        }
        let header = B64.encode(
            json!({ "alg": "RS256", "kid": "k1" })
                .to_string()
                .as_bytes(),
        );
        let input = format!("{header}.{}", B64.encode(c.to_string().as_bytes()));
        let signer =
            rsa::pkcs1v15::SigningKey::<sha2_11::Sha256>::new(key.unwrap_or(&self.key).clone());
        format!(
            "{input}.{}",
            B64.encode(&signer.sign(input.as_bytes()).to_bytes())
        )
    }
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn cloudflare_access_signs_in_by_email(pool: PgPool) {
    admin(&pool).await;
    sqlx::query("update auth.users set email = 'admin@example.com'")
        .execute(&pool)
        .await
        .unwrap();
    let team = AccessTeam::start().await;
    let api = Api::new(
        pool.clone(),
        WebAuth {
            cloudflare_access: Some(team.access()),
            ..Default::default()
        },
    );
    let (_, _, methods) = api
        .call(Method::GET, "/v1/auth/methods", Call::default())
        .await;
    assert_eq!(methods["cloudflare_access"], true);
    let sign_in = |assertion: Option<String>, cookie: Option<String>| {
        let api = &api;
        async move {
            api.call(
                Method::POST,
                "/v1/auth/cloudflare-access/sign-in",
                Call {
                    access: assertion.as_deref(),
                    cookie: cookie.as_deref(),
                    body: Some(json!({ "name": "Arc on macOS" })),
                    ..Default::default()
                },
            )
            .await
        }
    };
    let (status, headers, body) = sign_in(Some(team.assertion(json!({}), None)), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let first = session_cookie(&headers).unwrap();
    assert_eq!(api.whoami(&first).await["name"], "admin");
    // It isn't a fresh sign-in for sensitive actions.
    let (status, _, problem) = api
        .post(
            "/v1/auth/web-logins/approve",
            &first,
            json!({ "code": "KQ7-4MZ" }),
        )
        .await;
    assert_eq!(
        (status, &problem["type"]),
        (StatusCode::FORBIDDEN, &json!(STEP_UP))
    );
    // Again from the same browser: its old session goes.
    let (_, headers, _) = sign_in(Some(team.assertion(json!({}), None)), Some(first.clone())).await;
    let second = session_cookie(&headers).unwrap();
    assert_eq!(api.whoami(&first).await["kind"], "anonymous");
    assert_eq!(api.whoami(&second).await["name"], "admin");

    let other_key = rsa::PrivateKey::new(&mut rand::rng(), 1024).unwrap();
    for (what, assertion) in [
        ("none", None),
        (
            "another audience",
            Some(team.assertion(json!({ "aud": ["other"] }), None)),
        ),
        ("expired", Some(team.assertion(json!({ "exp": 1 }), None))),
        (
            "another team",
            Some(team.assertion(json!({ "iss": "https://evil.cloudflareaccess.com" }), None)),
        ),
        (
            "another key",
            Some(team.assertion(json!({}), Some(&other_key))),
        ),
        (
            "nobody's email",
            Some(team.assertion(json!({ "email": "zed@example.com" }), None)),
        ),
        (
            "a service token",
            Some(team.assertion(json!({ "email": null }), None)),
        ),
        ("not a JWT", Some("x.y.z".to_owned())),
    ] {
        let (status, headers, body) = sign_in(assertion, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{what}: {body}");
        assert!(session_cookie(&headers).is_none(), "{what}");
    }
    // Off unless configured.
    let off = Api::new(pool, WebAuth::default());
    let (status, ..) = off
        .call(
            Method::POST,
            "/v1/auth/cloudflare-access/sign-in",
            Call {
                access: Some(&team.assertion(json!({}), None)),
                body: Some(json!({})),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
