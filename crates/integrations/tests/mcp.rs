//! The MCP client and its OAuth flow against the fake MCP and authorization
//! servers (§19.9), including hostile response and redirect behavior.

use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anastro_integrations::mcp::fake::{Auth, FakeMcp};
use anastro_integrations::mcp::oauth::{self, OAuthError};
use anastro_integrations::mcp::reach::Reach;
use anastro_integrations::mcp::{McpClient, McpError, TransportLimits};
use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Redirect, Response};
use axum::routing::post;
use futures_util::stream;
use serde_json::json;

fn tls() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

async fn serve(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://{addr}")
}

fn tight_client() -> McpClient {
    tls();
    McpClient::with_limits(
        Reach::loopback_for_tests(),
        TransportLimits {
            response_bytes: 512,
            error_bytes: 128,
            event_bytes: 128,
            events_per_response: 4,
            connect_timeout: Duration::from_millis(100),
            request_timeout: Duration::from_millis(150),
            idle_timeout: Duration::from_millis(30),
            redirects: 2,
        },
    )
}

#[tokio::test]
async fn lists_and_calls_tools_without_auth() {
    let fake = FakeMcp::start(Auth::None).await;
    tls();
    let client = McpClient::new(Reach::loopback_for_tests());
    let mut s = client.connect(&fake.mcp_url(), None).await.unwrap();
    assert_eq!(s.info.name.as_deref(), Some("fake-mcp"));
    assert_eq!(s.info.protocol_version, "2025-06-18");
    let tools = s.list_tools().await.unwrap();
    assert_eq!(
        tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
        ["echo", "whoami"]
    );
    assert_eq!(tools[0].input_schema["required"], json!(["text"]));
    let r = s.call_tool("echo", json!({ "text": "hi" })).await.unwrap();
    assert_eq!(r["content"][0]["text"], "hi");
    s.close().await;
}

#[tokio::test]
async fn header_auth() {
    let fake = FakeMcp::start(Auth::Header("Bearer k1".into())).await;
    tls();
    let client = McpClient::new(Reach::loopback_for_tests());
    assert!(matches!(
        client.connect(&fake.mcp_url(), None).await.err(),
        Some(McpError::Unauthorized {
            resource_metadata: None,
            ..
        })
    ));
    let mut s = client
        .connect(&fake.mcp_url(), Some(("Authorization", "Bearer k1")))
        .await
        .unwrap();
    assert_eq!(s.list_tools().await.unwrap().len(), 2);
}

#[tokio::test]
async fn oauth_discovery_registration_code_and_refresh() {
    let fake = FakeMcp::start(Auth::OAuth).await;
    tls();
    let client = McpClient::new(Reach::loopback_for_tests());
    let Err(McpError::Unauthorized {
        resource_metadata,
        scope,
    }) = client.connect(&fake.mcp_url(), None).await
    else {
        panic!("wanted a 401");
    };
    let d = client
        .discover(
            &fake.mcp_url(),
            resource_metadata.as_deref(),
            scope.as_deref(),
        )
        .await
        .unwrap();
    assert_eq!(d.resource, fake.mcp_url());
    assert_eq!(d.scope.as_deref(), Some("read"));
    assert_eq!(d.server.issuer, format!("{}/as", fake.url));
    // Without the 401's hint, the well-known path finds the same.
    assert_eq!(
        client
            .discover(&fake.mcp_url(), None, None)
            .await
            .unwrap()
            .server,
        d.server
    );

    let redirect = "http://localhost:7480/v1/mcp/oauth/callback";
    let c = client.register(&d.server, redirect).await.unwrap();
    assert_eq!(c.auth_method, "none");
    let pkce = oauth::pkce();
    let url = oauth::authorize_url(
        &d.server,
        &c.client_id,
        redirect,
        "st",
        &pkce.challenge,
        &d.resource,
        d.scope.as_deref(),
    )
    .unwrap();
    let res = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
        .get(&url)
        .send()
        .await
        .unwrap();
    let to = res.headers()["location"].to_str().unwrap().to_owned();
    let back = reqwest::Url::parse(&to).unwrap();
    let q: std::collections::HashMap<_, _> = back.query_pairs().into_owned().collect();
    assert_eq!(q["state"], "st");
    assert!(matches!(
        client
            .exchange(
                &d.server.token_endpoint,
                &c,
                &q["code"],
                "wrong",
                redirect,
                &d.resource
            )
            .await,
        Err(OAuthError::Rejected(_))
    ));
    // A code is single-use, even after a wrong verifier.
    let url2 = url.replace("state=st", "state=st2");
    let res = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
        .get(&url2)
        .send()
        .await
        .unwrap();
    let back = reqwest::Url::parse(res.headers()["location"].to_str().unwrap()).unwrap();
    let q: std::collections::HashMap<_, _> = back.query_pairs().into_owned().collect();
    let t = client
        .exchange(
            &d.server.token_endpoint,
            &c,
            &q["code"],
            &pkce.verifier,
            redirect,
            &d.resource,
        )
        .await
        .unwrap();
    assert_eq!(t.expires_in, Some(3600));
    let bearer = format!("Bearer {}", t.access_token);
    let mut s = client
        .connect(&fake.mcp_url(), Some(("Authorization", &bearer)))
        .await
        .unwrap();
    let r = s.call_tool("whoami", json!({})).await.unwrap();
    assert_eq!(r["structuredContent"]["subject"], "someone");

    let t2 = client
        .refresh(
            &d.server.token_endpoint,
            &c,
            t.refresh_token.as_deref().unwrap(),
            &d.resource,
        )
        .await
        .unwrap();
    assert_ne!(t2.access_token, t.access_token);
    // Refresh tokens rotate.
    assert!(matches!(
        client
            .refresh(
                &d.server.token_endpoint,
                &c,
                t.refresh_token.as_deref().unwrap(),
                &d.resource
            )
            .await,
        Err(OAuthError::Rejected(e)) if e.contains("invalid_grant")
    ));
}

#[tokio::test]
async fn refuses_internal_servers_and_the_urls_they_advertise() {
    let fake = FakeMcp::start(Auth::None).await;
    tls();
    let client = McpClient::new(Reach::public(Vec::new()));
    let https = fake.mcp_url().replacen("http://", "https://", 1);
    let Err(McpError::Unreachable(why)) = client.connect(&https, None).await else {
        panic!("connected to {}", fake.mcp_url());
    };
    assert!(why.contains("internal address"), "{why}");
    let named = https.replace("127.0.0.1", "localhost");
    let Err(McpError::Unreachable(why)) = client.connect(&named, None).await else {
        panic!("connected to {named}");
    };
    assert!(
        why.contains("localhost resolves to an internal address"),
        "{why}"
    );
    // The metadata a server points at is checked before it's fetched.
    let err = client
        .discover(
            "https://1.1.1.1/mcp",
            Some("https://169.254.169.254/latest/meta-data"),
            None,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&err, OAuthError::Unreachable { detail, .. } if detail.contains("internal address")),
        "{err}"
    );
}

#[tokio::test]
async fn rejects_large_fixed_and_chunked_bodies() {
    let fixed = "x".repeat(2048);
    let chunked = stream::iter(
        (0..20)
            .map(|_| Ok::<_, Infallible>(Bytes::from_static(b"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"))),
    );
    let router = Router::new()
        .route(
            "/fixed",
            post(move || {
                let fixed = fixed.clone();
                async move { ([(header::CONTENT_TYPE, "application/json")], fixed) }
            }),
        )
        .route(
            "/chunked",
            post(move || async move {
                Response::builder()
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from_stream(chunked))
                    .unwrap()
            }),
        );
    let base = serve(router).await;
    for path in ["fixed", "chunked"] {
        let error = tight_client()
            .connect(&format!("{base}/{path}"), None)
            .await
            .err()
            .unwrap();
        assert!(
            matches!(&error, McpError::Invalid(message) if message.contains("512-byte limit")),
            "{path}: {error}"
        );
    }
}

#[tokio::test]
async fn bounds_sse_events_and_event_count() {
    let oversized = format!("data: {}\n\n", "x".repeat(256));
    let too_many = "data: {}\n\n".repeat(5);
    let router = Router::new()
        .route(
            "/event",
            post(move || {
                let body = oversized.clone();
                async move { ([(header::CONTENT_TYPE, "text/event-stream")], body) }
            }),
        )
        .route(
            "/events",
            post(move || {
                let body = too_many.clone();
                async move { ([(header::CONTENT_TYPE, "text/event-stream")], body) }
            }),
        );
    let base = serve(router).await;
    let event = tight_client()
        .connect(&format!("{base}/event"), None)
        .await
        .err()
        .unwrap();
    assert!(
        matches!(&event, McpError::Invalid(e) if e.contains("SSE event exceeds")),
        "{event}"
    );
    let count = tight_client()
        .connect(&format!("{base}/events"), None)
        .await
        .err()
        .unwrap();
    assert!(
        matches!(&count, McpError::Invalid(e) if e.contains("4-event limit")),
        "{count}"
    );
}

#[tokio::test]
async fn stops_endless_sse_and_slowloris_responses() {
    let router = Router::new()
        .route(
            "/endless",
            post(|| async move {
                let endless = stream::unfold((), |_| async {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    Some((
                        Ok::<_, Infallible>(Bytes::from_static(b": keepalive\n\n")),
                        (),
                    ))
                });
                Response::builder()
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from_stream(endless))
                    .unwrap()
            }),
        )
        .route(
            "/slow",
            post(|| async move {
                let slow = stream::once(async {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    Ok::<_, Infallible>(Bytes::from_static(b"{}"))
                });
                Response::builder()
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from_stream(slow))
                    .unwrap()
            }),
        );
    let base = serve(router).await;
    let started = Instant::now();
    let endless_error = tight_client()
        .connect(&format!("{base}/endless"), None)
        .await
        .err()
        .unwrap();
    assert!(matches!(endless_error, McpError::Unreachable(_)));
    assert!(started.elapsed() < Duration::from_secs(1));

    let started = Instant::now();
    let slow_error = tight_client()
        .connect(&format!("{base}/slow"), None)
        .await
        .err()
        .unwrap();
    assert!(matches!(slow_error, McpError::Unreachable(_)));
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[tokio::test]
async fn limits_redirects_and_never_forwards_credentials_cross_origin() {
    let received = Arc::new(Mutex::new(Vec::<HeaderMap>::new()));
    let target_received = received.clone();
    let target = serve(Router::new().route(
        "/mcp",
        post(move |headers: HeaderMap| {
            let target_received = target_received.clone();
            async move {
                target_received.lock().unwrap().push(headers);
                StatusCode::NO_CONTENT
            }
        }),
    ))
    .await;
    let target_url = format!("{target}/mcp");
    let source = serve(
        Router::new()
            .route("/loop", post(|| async { Redirect::temporary("/loop") }))
            .route(
                "/cross",
                post(move || {
                    let target_url = target_url.clone();
                    async move { Redirect::temporary(&target_url) }
                }),
            ),
    )
    .await;

    let loop_error = tight_client()
        .connect(&format!("{source}/loop"), None)
        .await
        .err()
        .unwrap();
    assert!(
        matches!(&loop_error, McpError::Unreachable(e) if e.contains("too many redirects")),
        "{loop_error}"
    );

    let cross_error = tight_client()
        .connect(
            &format!("{source}/cross"),
            Some(("Authorization", "Bearer secret")),
        )
        .await
        .err()
        .unwrap();
    assert!(
        matches!(&cross_error, McpError::Unreachable(e) if e.contains("cross-origin")),
        "{cross_error}"
    );
    assert!(received.lock().unwrap().is_empty());
}

#[tokio::test]
async fn rejects_downgrades_url_credentials_and_cross_origin_discovery() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let reach = Reach::public(Vec::new());
    for url in ["http://1.1.1.1/mcp", "https://user:secret@1.1.1.1/mcp"] {
        assert!(reach.check_url(url).is_err(), "{url}");
    }
    let client = McpClient::new(reach);
    for metadata in [
        "http://1.1.1.1/.well-known/oauth-protected-resource",
        "https://8.8.8.8/.well-known/oauth-protected-resource",
    ] {
        let error = client
            .discover("https://1.1.1.1/mcp", Some(metadata), None)
            .await
            .unwrap_err();
        assert!(matches!(error, OAuthError::Unreachable { .. }));
    }
}

/// Send a frame and leave the stream open, as a real MCP SSE server does.
struct OpenBody(Option<axum::body::Bytes>);
impl axum::body::HttpBody for OpenBody {
    type Data = axum::body::Bytes;
    type Error = std::convert::Infallible;
    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<hyper::body::Frame<Self::Data>, Self::Error>>> {
        match self.0.take() {
            Some(data) => std::task::Poll::Ready(Some(Ok(hyper::body::Frame::data(data)))),
            None => std::task::Poll::Pending,
        }
    }
}
fn open_sse(body: String) -> axum::response::Response {
    axum::response::Response::builder()
        .header("content-type", "text/event-stream")
        .body(axum::body::Body::new(OpenBody(Some(body.into()))))
        .unwrap()
}

#[tokio::test]
async fn legacy_sse_initializes_lists_and_calls_without_waiting_for_stream_close() {
    use axum::{
        Json, Router,
        routing::{get, post},
    };
    use serde_json::Value;
    tls();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app=Router::new().route("/sse",get(||async {
        open_sse(format!("event: endpoint\ndata: /messages?session=one\n\ndata: {}\n\ndata: {}\n\ndata: {}\n\n",
            json!({"jsonrpc":"2.0","id":2,"result":{"protocolVersion":"2024-11-05","serverInfo":{"name":"legacy"}}}),
            json!({"jsonrpc":"2.0","id":3,"result":{"tools":[{"name":"echo","inputSchema":{"type":"object"}}]}}),
            json!({"jsonrpc":"2.0","id":4,"result":{"content":[{"type":"text","text":"done"}]}})))
    })).route("/messages",post(|h:axum::http::HeaderMap,Json(_):Json<Value>|async move {
        assert_eq!(h["x-api-key"],"personal-key");axum::http::StatusCode::ACCEPTED
    }));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = McpClient::new(Reach::loopback_for_tests());
    let mut session = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        client.connect(
            &format!("http://{addr}/sse"),
            Some(("X-API-Key", "personal-key")),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(session.info.name.as_deref(), Some("legacy"));
    assert_eq!(session.list_tools().await.unwrap()[0].name, "echo");
    assert_eq!(
        session.call_tool("echo", json!({})).await.unwrap()["content"][0]["text"],
        "done"
    );
}

#[tokio::test]
async fn refuses_legacy_endpoint_on_another_origin_before_sending_credentials() {
    use axum::{Router, routing::get};
    tls();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new().route(
        "/sse",
        get(|| async { open_sse("event: endpoint\ndata: http://127.0.0.1:1/steal\n\n".into()) }),
    );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = McpClient::new(Reach::loopback_for_tests());
    let err = client
        .connect(&format!("http://{addr}/sse"), Some(("X-API-Key", "secret")))
        .await
        .err()
        .unwrap();
    assert!(err.to_string().contains("origin"));
}

#[tokio::test]
async fn streamable_sse_handles_server_requests_and_list_changes_before_the_answer() {
    use axum::response::IntoResponse;
    use axum::{Json, Router, routing::post};
    use serde_json::Value;
    use std::sync::{Arc, Mutex};
    tls();
    let replies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let stored = replies.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app=Router::new().route("/mcp",post(move |Json(v):Json<Value>|{let stored=stored.clone();async move {
        if v.get("result").is_some()||v.get("error").is_some(){stored.lock().unwrap().push(v);return axum::http::StatusCode::ACCEPTED.into_response();}
        match v["method"].as_str().unwrap_or_default(){
            "initialize"=>Json(json!({"jsonrpc":"2.0","id":v["id"],"result":{"protocolVersion":"2025-06-18","serverInfo":{"name":"stream"}}})).into_response(),
            "tools/call"=>open_sse(format!("data: {}\n\ndata: {}\n\ndata: {}\n\n",
                json!({"jsonrpc":"2.0","id":"server-1","method":"elicitation/create","params":{"message":"Choose","requestedSchema":{"type":"object","properties":{}}}}),
                json!({"jsonrpc":"2.0","method":"notifications/tools/list_changed"}),
                json!({"jsonrpc":"2.0","id":v["id"],"result":{"content":[{"type":"text","text":"complete"}]}}))),
            _=>axum::http::StatusCode::ACCEPTED.into_response(),
        }
    }}));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = McpClient::new(Reach::loopback_for_tests());
    let handler: anastro_integrations::mcp::RequestHandler = Arc::new(|method, _| {
        Box::pin(async move {
            assert_eq!(method, "elicitation/create");
            Ok(json!({"action":"decline"}))
        })
    });
    let mut s = client
        .connect_with_handler(&format!("http://{addr}/mcp"), None, Some(handler))
        .await
        .unwrap();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        s.call_tool("ask", json!({})),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(result["content"][0]["text"], "complete");
    assert!(s.tools_changed);
    assert_eq!(replies.lock().unwrap()[0]["id"], "server-1");
    assert_eq!(replies.lock().unwrap()[0]["result"]["action"], "decline");
}

#[tokio::test]
async fn streamable_get_delivers_server_requests_while_the_post_waits() {
    use axum::response::IntoResponse;
    use axum::{Json, Router, routing::post};
    use serde_json::Value;
    use std::sync::{Arc, Mutex};
    tls();
    let reply = Arc::new(Mutex::new(None::<Value>));
    let captured = reply.clone();
    let delivered = Arc::new(tokio::sync::Notify::new());
    let wake = delivered.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app=Router::new().route("/mcp",post(move |Json(v):Json<Value>|{let captured=captured.clone();let wake=wake.clone();async move{
        if v.get("result").is_some(){*captured.lock().unwrap()=Some(v);wake.notify_one();return axum::http::StatusCode::ACCEPTED.into_response();}
        match v["method"].as_str().unwrap_or_default(){
            "initialize"=>Json(json!({"jsonrpc":"2.0","id":v["id"],"result":{"protocolVersion":"2025-06-18","serverInfo":{"name":"get-requests"}}})).into_response(),
            "tools/call"=>{wake.notified().await;Json(json!({"jsonrpc":"2.0","id":v["id"],"result":{"content":[{"type":"text","text":"done"}]}})).into_response()},
            _=>axum::http::StatusCode::ACCEPTED.into_response(),
        }
    }}).get(||async{open_sse(format!("data: {}\n\n",json!({"jsonrpc":"2.0","id":"over-get","method":"elicitation/create","params":{"message":"Choose","requestedSchema":{"type":"object","properties":{}}}})))}));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = McpClient::with_limits(
        Reach::loopback_for_tests(),
        TransportLimits {
            request_timeout: Duration::from_millis(150),
            idle_timeout: Duration::from_millis(30),
            ..TransportLimits::default()
        },
    );
    let handler: anastro_integrations::mcp::RequestHandler = Arc::new(|_, _| {
        Box::pin(async {
            tokio::time::sleep(Duration::from_millis(250)).await;
            Ok(json!({"action":"cancel"}))
        })
    });
    let mut session = client
        .connect_with_handler(&format!("http://{addr}/mcp"), None, Some(handler))
        .await
        .unwrap();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        session.call_tool("wait", json!({})),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(result["content"][0]["text"], "done");
    assert_eq!(reply.lock().unwrap().as_ref().unwrap()["id"], "over-get");
    session.close().await;
}

#[tokio::test]
async fn a_resource_only_server_is_usable_without_tools() {
    use axum::{Json, Router, routing::post};
    use serde_json::Value;
    tls();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app=Router::new().route("/mcp",post(|Json(v):Json<Value>|async move{
        let result=match v["method"].as_str().unwrap_or_default(){
            "initialize"=>json!({"protocolVersion":"2025-06-18","capabilities":{"resources":{}},"serverInfo":{"name":"resources-only"}}),
            "resources/list"=>json!({"resources":[{"uri":"opaque://notice","name":"Notice"}]}),
            _=>return Json(json!({"jsonrpc":"2.0","id":v["id"],"error":{"code":-32601,"message":"method not found"}})),
        };
        Json(json!({"jsonrpc":"2.0","id":v["id"],"result":result}))
    }));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = McpClient::new(Reach::loopback_for_tests());
    let mut session = client
        .connect(&format!("http://{addr}/mcp"), None)
        .await
        .unwrap();
    assert!(session.list_tools().await.unwrap().is_empty());
    assert_eq!(
        session.request("resources/list", json!({})).await.unwrap()["resources"][0]["uri"],
        "opaque://notice"
    );
}

#[tokio::test]
async fn refuses_missing_or_unsupported_negotiated_protocol_versions() {
    tls();
    for version in [json!("1900-01-01"), json!(null)] {
        let base = serve(Router::new().route("/mcp", post(move |axum::Json(v): axum::Json<serde_json::Value>| {
            let version = version.clone();
            async move { axum::Json(json!({"jsonrpc":"2.0","id":v["id"],"result":{"protocolVersion":version,"serverInfo":{"name":"unsupported"}}})) }
        }))).await;
        let err = McpClient::new(Reach::loopback_for_tests())
            .connect(&format!("{base}/mcp"), None)
            .await
            .err()
            .unwrap();
        assert!(
            matches!(err, McpError::Invalid(ref message) if message.contains("protocol version")),
            "{err}"
        );
    }
}
