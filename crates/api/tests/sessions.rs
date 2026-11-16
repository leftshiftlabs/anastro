//! Web sign-in and sessions end to end, on real Postgres (`just test`): a
//! browser's code approved by a device, the cookie it gets, and what that
//! cookie may do.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use anastro_api::auth::web::WebAuth;
use anastro_api::{AppState, ServeOptions, app};
use anastro_db::{Db, PgPool};
use anastro_iroh_transport::{EndpointId, Peer, SecretKey};
use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const HOST: &str = "ui.example.test";
const ORIGIN: &str = "https://ui.example.test";

struct Api {
    router: Router,
    bindings: Mutex<HashMap<String, String>>,
}

#[derive(Default)]
struct Call<'a> {
    peer: Option<EndpointId>,
    cookie: Option<&'a str>,
    origin: Option<&'a str>,
    account_binding: Option<&'a str>,
    body: Option<Value>,
}

impl Api {
    fn new(pool: PgPool) -> Self {
        Self {
            router: app(
                AppState {
                    db: Some(pool.into()),
                    auth: Arc::new(WebAuth {
                        ui_hostname: Some(HOST.to_owned()),
                        ..Default::default()
                    }),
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
        let automatic_binding = c.cookie.and_then(|cookie| {
            c.account_binding
                .is_none()
                .then(|| self.bindings.lock().unwrap().get(cookie).cloned())
                .flatten()
        });
        let mut req = Request::builder()
            .method(method.clone())
            .uri(path)
            .header(header::HOST, HOST);
        if c.body.is_some() {
            req = req.header("content-type", "application/json");
        }
        if let Some(cookie) = c.cookie {
            req = req.header(header::COOKIE, cookie);
        }
        if let Some(origin) = c.origin.or_else(|| c.cookie.map(|_| ORIGIN)) {
            req = req.header(header::ORIGIN, origin);
        }
        if let Some(binding) = c.account_binding.or(automatic_binding.as_deref()) {
            req = req.header("x-anastro-account-binding", binding);
        }
        let mut req = req
            .body(c.body.map_or(Body::empty(), |b| Body::from(b.to_string())))
            .unwrap();
        if let Some(id) = c.peer {
            req.extensions_mut().insert(Peer(id));
        }
        let res = self.router.clone().oneshot(req).await.unwrap();
        let (status, headers) = (res.status(), res.headers().clone());
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap_or_default();
        if method == Method::GET
            && path == "/v1/auth/whoami"
            && let (Some(cookie), Some(binding)) = (c.cookie, body["device"].as_str())
            && binding.starts_with("session:")
        {
            self.bindings
                .lock()
                .unwrap()
                .insert(cookie.to_owned(), binding.to_owned());
        }
        (status, headers, body)
    }

    /// Start a sign-in, approve it from `device`, and return the cookie.
    async fn sign_in(&self, device: EndpointId) -> String {
        let (status, _, login) = self
            .call(
                Method::POST,
                "/v1/auth/web-logins",
                Call {
                    body: Some(json!({ "name": "Firefox on macOS" })),
                    ..Default::default()
                },
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{login}");
        let (status, _, approved) = self
            .call(
                Method::POST,
                "/v1/auth/web-logins/approve",
                Call {
                    peer: Some(device),
                    body: Some(json!({ "code": login["code"].as_str().unwrap().to_lowercase() })),
                    ..Default::default()
                },
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{approved}");
        assert_eq!(approved["name"], "Firefox on macOS");
        let (status, headers, state) = self
            .call(
                Method::POST,
                "/v1/auth/web-logins/complete",
                Call {
                    body: Some(json!({ "secret": login["secret"] })),
                    ..Default::default()
                },
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(state["status"], "signed_in");
        let set = headers[header::SET_COOKIE].to_str().unwrap().to_owned();
        assert!(
            set.contains("HttpOnly") && set.contains("SameSite=Strict"),
            "{set}"
        );
        assert!(set.contains("Secure"), "configured HTTPS UI: {set}");
        let cookie = set.split(';').next().unwrap().to_owned();
        let me = self
            .call(
                Method::GET,
                "/v1/auth/whoami",
                Call {
                    cookie: Some(&cookie),
                    ..Default::default()
                },
            )
            .await
            .2;
        assert!(me["device"].as_str().unwrap().starts_with("session:"));
        cookie
    }
}

fn key() -> EndpointId {
    SecretKey::generate().public()
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_device_signs_a_browser_in(pool: PgPool) {
    let db = Db::from(pool.clone());
    let device = key();
    anastro_db::auth::bootstrap_admin(&db, "admin", &device.to_string())
        .await
        .unwrap();
    let api = Api::new(pool.clone());

    // Before approval the browser waits; nobody is signed in.
    let (_, _, login) = api
        .call(
            Method::POST,
            "/v1/auth/web-logins",
            Call {
                body: Some(json!({})),
                ..Default::default()
            },
        )
        .await;
    let (_, headers, state) = api
        .call(
            Method::POST,
            "/v1/auth/web-logins/complete",
            Call {
                body: Some(json!({ "secret": login["secret"] })),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(state["status"], "pending");
    assert!(headers.get(header::SET_COOKIE).is_none());

    let cookie = api.sign_in(device).await;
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
    assert_eq!(me["kind"], "user");
    assert_eq!(me["name"], "admin");
    assert!(me["device"].as_str().unwrap().starts_with("session:"));

    // The session acts as the user from the configured UI origin and with the
    // binding returned by its bootstrap request.
    let (status, _, orgs) = api
        .call(
            Method::GET,
            "/v1/orgs",
            Call {
                cookie: Some(&cookie),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{orgs}");
    assert_eq!(orgs.as_array().unwrap().len(), 1);

    // Another site can't use it.
    let (status, ..) = api
        .call(
            Method::POST,
            "/v1/orgs",
            Call {
                cookie: Some(&cookie),
                origin: Some("https://evil.example"),
                body: Some(json!({ "name": "evil" })),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // A session signed in by a device's code approves no devices or other
    // sign-ins until it re-authenticates with a passkey or OIDC.
    for (path, body) in [
        (
            "/v1/auth/devices",
            json!({ "endpoint_id": "nope", "name": "x" }),
        ),
        ("/v1/auth/web-logins/approve", json!({ "code": "KQ7-4MZ" })),
    ] {
        let (status, _, problem) = api
            .call(
                Method::POST,
                path,
                Call {
                    cookie: Some(&cookie),
                    body: Some(body),
                    ..Default::default()
                },
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
        assert_eq!(
            problem["type"], "urn:anastro:problem:step-up-required",
            "{path}"
        );
    }

    // The sign-in was single-use.
    let (_, _, again) = api
        .call(
            Method::POST,
            "/v1/auth/web-logins/complete",
            Call {
                body: Some(json!({ "secret": "anastro_wl_nope" })),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(again["status"], "expired");

    let (status, _, sessions) = api
        .call(
            Method::GET,
            "/v1/auth/sessions",
            Call {
                peer: Some(device),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(sessions.as_array().unwrap().len(), 1);
    assert_eq!(sessions[0]["name"], "Firefox on macOS");
    assert_eq!(sessions[0]["approved_by"], device.to_string());
    assert_eq!(sessions[0]["auth_method"], "device_code");

    // Signing out revokes it and drops the cookie.
    let (status, headers, _) = api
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
    assert!(
        headers[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .contains("Max-Age=0")
    );
    let (_, _, me) = api
        .call(
            Method::GET,
            "/v1/auth/whoami",
            Call {
                cookie: Some(&cookie),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(me["kind"], "anonymous");
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn sessions_end(pool: PgPool) {
    let db = Db::from(pool.clone());
    let device = key();
    anastro_db::auth::bootstrap_admin(&db, "admin", &device.to_string())
        .await
        .unwrap();
    let api = Api::new(pool.clone());
    let whoami = |cookie: String| {
        let api = &api;
        async move {
            api.call(
                Method::GET,
                "/v1/auth/whoami",
                Call {
                    cookie: Some(&cookie),
                    ..Default::default()
                },
            )
            .await
            .2["kind"]
                .clone()
        }
    };

    // Idle too long.
    let idle = api.sign_in(device).await;
    assert_eq!(whoami(idle.clone()).await, "user");
    sqlx::query("update auth.web_sessions set last_seen_at = now() - interval '3 hours'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(whoami(idle).await, "anonymous");

    // Revoked from a device.
    let revoked = api.sign_in(device).await;
    let (_, _, list) = api
        .call(
            Method::GET,
            "/v1/auth/sessions",
            Call {
                peer: Some(device),
                ..Default::default()
            },
        )
        .await;
    let id = list[0]["id"].as_str().unwrap().to_owned();
    let (status, ..) = api
        .call(
            Method::DELETE,
            &format!("/v1/auth/sessions/{id}"),
            Call {
                peer: Some(device),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(whoami(revoked).await, "anonymous");

    // Its user disabled.
    let disabled = api.sign_in(device).await;
    sqlx::query("update auth.users set disabled_at = now()")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(whoami(disabled).await, "anonymous");
}
