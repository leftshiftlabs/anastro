//! The node API identifies callers from the snapshot `apid` writes, not Postgres.

use std::collections::BTreeMap;
use std::sync::Arc;

use anastro_api::auth::{Identities, parse_snapshot, render_snapshot};
use anastro_api::node::{ConfigStore, NodeState, Postgres};
use anastro_api::node_app;
use anastro_db::auth::Identity;
use anastro_iroh_transport::{EndpointId, Peer, SecretKey};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::Value;
use tokio::sync::watch;
use tower::ServiceExt;

fn user(role: Option<&str>, device: EndpointId) -> Identity {
    Identity::User {
        id: uuid::Uuid::now_v7(),
        name: "u".into(),
        cluster_role: role.map(Into::into),
        device: device.to_string(),
    }
}

async fn call(app: &Router, method: Method, path: &str, peer: EndpointId) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .body(Body::empty())
        .unwrap();
    req.extensions_mut().insert(Peer(peer));
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

#[tokio::test]
async fn callers_are_identified_from_the_snapshot() {
    let viewer = SecretKey::generate().public();
    let operator = SecretKey::generate().public();
    let stranger = SecretKey::generate().public();
    let identities = BTreeMap::from([
        (viewer.to_string(), user(Some("cluster:viewer"), viewer)),
        (
            operator.to_string(),
            user(Some("cluster:operator"), operator),
        ),
    ]);
    let snapshot = parse_snapshot(&render_snapshot(&identities)).unwrap();
    assert_eq!(snapshot.len(), 2);
    let (tx, rx) = watch::channel(Arc::new(snapshot));
    let app = node_app(
        NodeState {
            node: "cp1".into(),
            services: vec![("apid".into(), "anastro-apid.service".into())],
            postgres: Postgres::Single {
                unit: "postgresql.service".into(),
            },
            backups: None,
            config: Arc::new(
                ConfigStore::open(std::env::temp_dir().join("anastro-none.json")).unwrap(),
            ),
            layout: None,
            secrets: None,
            reset: None,
            alerts: Default::default(),
        },
        Identities::Snapshot(rx),
    );

    let (status, body) = call(&app, Method::GET, "/v1/version", viewer).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["node"], "cp1");
    assert_eq!(
        call(&app, Method::GET, "/v1/version", stranger).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call(&app, Method::POST, "/v1/services/apid/restart", viewer)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    // Allowed, then refused by the handler: only the node's own services exist.
    assert_eq!(
        call(&app, Method::POST, "/v1/services/sshd/restart", operator)
            .await
            .0,
        StatusCode::NOT_FOUND
    );

    // A new snapshot without the viewer takes effect on the next request.
    tx.send_replace(Arc::new(
        parse_snapshot(&render_snapshot(&BTreeMap::from([(
            operator.to_string(),
            user(Some("cluster:operator"), operator),
        )])))
        .unwrap(),
    ));
    assert_eq!(
        call(&app, Method::GET, "/v1/version", viewer).await.0,
        StatusCode::UNAUTHORIZED
    );
}
