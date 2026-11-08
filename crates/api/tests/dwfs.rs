//! `dwfs/1` end to end through the router, on real Postgres. Requests carry a
//! `Peer` extension the way the iroh transport sets it.

use std::sync::Arc;

use anastro_api::dwfs::DwfsState;
use anastro_api::dwfs_app;
use anastro_api_types::dwfs::LeaseMode;
use anastro_db::{Db, PgPool};
use anastro_iroh_transport::{EndpointId, Peer, SecretKey};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use dwfs_control::catalog::{self, LeaseTiming};
use dwfs_control::ids::SnapshotId;
use dwfs_control::token::{self, LeaseSigner};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use time::OffsetDateTime;
use tower::ServiceExt;
use uuid::Uuid;

async fn call(
    app: &Router,
    method: Method,
    path: &str,
    peer: Option<EndpointId>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(path);
    if body.is_some() {
        req = req.header("content-type", "application/json");
    }
    let mut req = req
        .body(body.map_or(Body::empty(), |b| Body::from(b.to_string())))
        .unwrap();
    if let Some(id) = peer {
        req.extensions_mut().insert(Peer(id));
    }
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn runners_lease_commit_and_locate(pool: PgPool) {
    let db = Db::from(pool.clone());
    let signer = Arc::new(LeaseSigner::new(SecretKey::generate()));
    let app = dwfs_app(DwfsState {
        db: db.clone(),
        signer: Some(signer.clone()),
        timing: LeaseTiming::default(),
        credentials: None,
        store: None,
        links: None,
    });
    let runner = SecretKey::generate().public();
    let stranger = SecretKey::generate().public();

    let org = Uuid::new_v4();
    sqlx::query("insert into auth.orgs (id, name) values ($1, 'acme')")
        .bind(org)
        .execute(&pool)
        .await
        .unwrap();
    let ws = {
        let mut conn = db.write().await.unwrap();
        let ws = catalog::create_workspace(&mut conn, org, "api")
            .await
            .unwrap();
        catalog::grant(
            &mut conn,
            ws.workspace,
            &runner.to_string(),
            LeaseMode::Rw,
            None,
        )
        .await
        .unwrap();
        ws
    };
    // What keyd stores (§13.13); the lease hands them out.
    sqlx::query("update dwfs.orgs set wrapped_ock = 'ock' where org_id = $1")
        .bind(org)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("update dwfs.lineages set wrapped_lmk = 'lmk' where id = $1")
        .bind(ws.lineage)
        .execute(&pool)
        .await
        .unwrap();
    let acquire = json!({"mode": "rw", "branch": ws.branch});

    let (status, _) = call(
        &app,
        Method::POST,
        "/v1/leases",
        None,
        Some(acquire.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = call(
        &app,
        Method::POST,
        "/v1/leases",
        Some(stranger),
        Some(acquire.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, lease) = call(
        &app,
        Method::POST,
        "/v1/leases",
        Some(runner),
        Some(acquire.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{lease}");
    assert_eq!(lease["epoch"], 1);
    assert!(lease["credentials"].is_null());
    assert_eq!(
        (lease["wrapped_lmk"].as_str(), lease["wrapped_ock"].as_str()),
        (Some("bG1r"), Some("b2Nr"))
    );
    let key: EndpointId = lease["token_key"].as_str().unwrap().parse().unwrap();
    assert_eq!(key, signer.public());
    let claims = token::verify_for(
        &key,
        lease["token"].as_str().unwrap(),
        &runner,
        OffsetDateTime::now_utc(),
    )
    .unwrap();
    assert_eq!(
        (claims.org, claims.epoch, claims.branch),
        (org, 1, Some(ws.branch))
    );
    let lease_id = lease["id"].as_str().unwrap().to_owned();

    // The head CAS: ok, then a stale parent conflicts.
    let s1 = SnapshotId::of(b"s1");
    let commit = |snap: &SnapshotId, parent: Option<&SnapshotId>| {
        json!({
            "lease": lease_id,
            "expected_parent": parent.map(|p| p.to_string()),
            "epoch": 1,
            "snapshot": snap.to_string(),
            "manifest_key": format!("o/{org}/snap/{snap}"),
        })
    };
    let path = format!("/v1/branches/{}/commit", ws.branch);
    let (status, r) = call(
        &app,
        Method::POST,
        &path,
        Some(runner),
        Some(commit(&s1, None)),
    )
    .await;
    assert_eq!(
        (status, r["outcome"].as_str()),
        (StatusCode::OK, Some("ok")),
        "{r}"
    );
    let s2 = SnapshotId::of(b"s2");
    let (_, r) = call(
        &app,
        Method::POST,
        &path,
        Some(runner),
        Some(commit(&s2, None)),
    )
    .await;
    assert_eq!(r["outcome"], "conflict");
    assert_eq!(r["head"], s1.to_string());
    let (status, _) = call(
        &app,
        Method::POST,
        &path,
        Some(runner),
        Some(
            json!({"lease": lease_id, "expected_parent": null, "epoch": 1,
                    "snapshot": "nope", "manifest_key": "x"}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, snap) = call(
        &app,
        Method::GET,
        &format!("/v1/snapshots/{s2}"),
        Some(runner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(snap["state"], "orphaned");
    let (status, _) = call(
        &app,
        Method::GET,
        &format!("/v1/snapshots/{s2}"),
        Some(stranger),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let id = "11".repeat(32);
    let pack = "22".repeat(32);
    let (status, _) = call(
        &app,
        Method::POST,
        "/v1/locations",
        Some(runner),
        Some(json!({"lease": lease_id, "locations": [{"id": id, "pack": pack, "offset": 0, "len": 10}]})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, found) = call(
        &app,
        Method::POST,
        "/v1/locations/lookup",
        Some(runner),
        Some(json!({"lease": lease_id, "ids": [id, "33".repeat(32)]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(found["locations"].as_array().unwrap().len(), 1);

    // No credential issuer or store wired: those calls say so.
    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/v1/leases/{lease_id}/presign"),
        Some(runner),
        Some(json!({"packs": [pack]})),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);

    let (status, renewed) = call(
        &app,
        Method::POST,
        &format!("/v1/leases/{lease_id}/renew"),
        Some(runner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{renewed}");
    let (status, _) = call(
        &app,
        Method::DELETE,
        &format!("/v1/leases/{lease_id}"),
        Some(runner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/v1/leases/{lease_id}/renew"),
        Some(runner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
}
