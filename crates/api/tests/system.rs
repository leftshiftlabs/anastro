use anastro_api::{AppState, ServeOptions, app, cluster_openapi, node_openapi, policies};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tower::ServiceExt;

async fn get(path: &str) -> (StatusCode, serde_json::Value) {
    let app = app(
        AppState {
            db: None,
            agents: None,
        },
        ServeOptions { ui_dir: None },
    );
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
