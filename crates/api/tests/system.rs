use anastro_api::{AppState, ServeOptions, app, cluster_openapi, node_openapi, policies};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tower::ServiceExt;

async fn get(path: &str) -> (StatusCode, serde_json::Value) {
    let app = app(AppState::default(), ServeOptions { ui_dir: None });
    let res = app
        .oneshot(Request::get(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

#[tokio::test]
async fn healthz_without_database() {
    let (status, body) = get("/healthz").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ok");
    assert_eq!(body["database"], "disabled");
}

#[tokio::test]
async fn liveness_stays_up_while_readiness_is_closed() {
    let dir = tempfile::tempdir().unwrap();
    let readiness = dir.path().join("readiness.json");
    std::fs::write(
        &readiness,
        format!(
            r#"{{"version":1,"ready":false,"reason":"garage-peers","checked_at":{}}}"#,
            time::OffsetDateTime::now_utc().unix_timestamp()
        ),
    )
    .unwrap();
    let app = app(
        AppState {
            readiness_file: Some(readiness),
            ..Default::default()
        },
        ServeOptions { ui_dir: None },
    );
    let get = |path: &'static str| {
        app.clone()
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
    };
    assert_eq!(
        get("/healthz").await.unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(get("/livez").await.unwrap().status(), StatusCode::OK);
}

#[tokio::test]
async fn version() {
    let (status, body) = get("/v1/version").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));
}

#[tokio::test]
async fn serves_its_own_spec() {
    let (status, body) = get("/api/openapi/cluster.json").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["paths"]["/healthz"].is_object());
}

#[test]
fn every_operation_compiles_to_a_policy() {
    policies(&cluster_openapi(), "cluster.json").unwrap();
    policies(&node_openapi(), "node.json").unwrap();
}

#[tokio::test]
async fn ui_dir_serves_the_app_beside_the_api() {
    let dist = tempfile::tempdir().unwrap();
    std::fs::write(dist.path().join("index.html"), "<div id=root></div>").unwrap();
    let app = app(
        AppState::default(),
        ServeOptions {
            ui_dir: Some(dist.path().to_owned()),
        },
    );
    let get = |path: &'static str| {
        app.clone()
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
    };
    for path in ["/", "/machines"] {
        let res = get(path).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK, "{path}");
        let body = res.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&body[..], b"<div id=root></div>", "{path}");
    }
    assert_eq!(get("/healthz").await.unwrap().status(), StatusCode::OK);
    assert_eq!(
        get("/v1/nope").await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
}
