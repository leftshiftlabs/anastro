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
            services: vec![
                ("apid".into(), "anastro-apid.service".into()),
                ("etcd".into(), "etcd.service".into()),
            ],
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
            bootstrap_admin: None,
            alerts: Default::default(),
            hardware: None,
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

    assert_eq!(
        call(&app, Method::POST, "/v1/services/etcd/restart", operator)
            .await
            .0,
        StatusCode::CONFLICT,
        "etcd restart without configuration is refused before systemctl"
    );
    assert_eq!(
        call(&app, Method::POST, "/v1/services/etcd/restart", viewer)
            .await
            .0,
        StatusCode::FORBIDDEN,
    );

    for peer in [viewer, operator] {
        assert_eq!(
            call(&app, Method::PUT, "/v1/secrets?recover_etcd=true", peer)
                .await
                .0,
            StatusCode::FORBIDDEN,
            "recovery cannot bypass cluster:admin"
        );
    }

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

/// A node has no shell, so the operator names the first admin through it (§18.3).
#[tokio::test]
async fn admins_name_the_first_admin_and_no_one_else_does() {
    let admin = SecretKey::generate().public();
    let operator = SecretKey::generate().public();
    let device = SecretKey::generate().public();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("anastro-bootstrap/admin");
    let identities = BTreeMap::from([
        (admin.to_string(), user(Some("cluster:admin"), admin)),
        (
            operator.to_string(),
            user(Some("cluster:operator"), operator),
        ),
    ]);
    let (_tx, rx) = watch::channel(Arc::new(
        parse_snapshot(&render_snapshot(&identities)).unwrap(),
    ));
    let app = node_app(
        NodeState {
            node: "cp1".into(),
            services: Vec::new(),
            postgres: Postgres::Single {
                unit: "postgresql.service".into(),
            },
            backups: None,
            config: Arc::new(ConfigStore::open(dir.path().join("config.json")).unwrap()),
            layout: None,
            secrets: None,
            reset: None,
            bootstrap_admin: Some(file.clone()),
            alerts: Default::default(),
            hardware: None,
        },
        Identities::Snapshot(rx),
    );
    let put = |peer: EndpointId, id: String| {
        let app = app.clone();
        async move {
            let mut req = Request::builder()
                .method(Method::PUT)
                .uri("/v1/bootstrap-admin")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({ "endpoint_id": id }).to_string(),
                ))
                .unwrap();
            req.extensions_mut().insert(Peer(peer));
            app.oneshot(req).await.unwrap().status()
        }
    };

    assert_eq!(
        put(operator, device.to_string()).await,
        StatusCode::FORBIDDEN
    );
    assert!(!file.exists());
    assert_eq!(
        put(admin, "not-a-key".into()).await,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(put(admin, device.to_string()).await, StatusCode::NO_CONTENT);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap().trim(),
        device.to_string()
    );
}
