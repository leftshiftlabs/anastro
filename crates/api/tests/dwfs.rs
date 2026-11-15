//! `dwfs/1` end to end through the router, on real Postgres. Requests carry a
//! `Peer` extension the way the iroh transport sets it.

use std::sync::Arc;

use anastro_api::dwfs::{DwfsState, ThreadLinks};
use anastro_api::dwfs_app;
use anastro_api_types::dwfs::{LeaseMode, TempCredentials};
use anastro_db::{Db, PgPool};
use anastro_dwfs_engine::crypto::{Key32, MetaKeys};
use anastro_dwfs_engine::snapshot::{RefManifest, RootRef, SnapshotBody};
use anastro_iroh_transport::{EndpointId, Peer, SecretKey};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use dwfs_control::catalog::{self, LeaseTiming};
use dwfs_control::format::{EntryKind, encode_pack};
use dwfs_control::ids::{ObjectId, SnapshotId, pack_key, snapshot_key};
use dwfs_control::store::{Credentials, MemoryStore, Presigned};
use dwfs_control::token::{self, LeaseSigner};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use time::OffsetDateTime;
use tower::ServiceExt;
use uuid::Uuid;

struct ExactCredentials;

fn snapshot_object(parent: Option<&SnapshotId>, epoch: i64, seed: u8) -> (SnapshotId, Vec<u8>) {
    let body = SnapshotBody {
        root: RootRef {
            id: anastro_dwfs_engine::ids::NodeId([seed; 32]),
            loc: None,
        },
        next_ino: 2,
        sealed_at_ns: 0,
        org: Uuid::nil(),
        lineage: Uuid::nil(),
        branch: None,
        prefetch: Vec::new(),
    };
    let parent = parent.map(|id| id.as_str().parse().unwrap());
    let meta = MetaKeys::new(&Key32::from_bytes([7; 32]));
    let (id, bytes) = anastro_dwfs_engine::snapshot::build(
        &meta,
        parent,
        epoch as u64,
        &RefManifest::default(),
        &body,
    );
    (id.to_hex().parse().unwrap(), bytes)
}

#[async_trait::async_trait]
impl Credentials for ExactCredentials {
    async fn read_only(
        &self,
        org: Uuid,
        expires_at: OffsetDateTime,
    ) -> anyhow::Result<TempCredentials> {
        Ok(TempCredentials {
            endpoint: "file:///tmp/dwfs-test".into(),
            region: "auto".into(),
            bucket: String::new(),
            prefix: format!("o/{org}/"),
            path_style: true,
            access_key_id: String::new(),
            secret_access_key: String::new(),
            session_token: None,
            expires_at,
        })
    }

    async fn presign_put(
        &self,
        _key: &str,
        _expires_at: OffsetDateTime,
    ) -> anyhow::Result<Presigned> {
        unreachable!("this test does not presign")
    }
}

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
    let store = Arc::new(MemoryStore::new());
    let app = dwfs_app(DwfsState {
        db: db.clone(),
        signer: Some(signer.clone()),
        timing: LeaseTiming::default(),
        credentials: None,
        store: Some(store.clone()),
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
    let (s1, bytes) = snapshot_object(None, 1, 1);
    store.insert_at(&snapshot_key(org, &s1), bytes, OffsetDateTime::now_utc());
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
    let (s2, bytes) = snapshot_object(None, 1, 2);
    store.insert_at(&snapshot_key(org, &s2), bytes, OffsetDateTime::now_utc());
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
        Some(json!({"lease": lease_id, "locations": [{"id": "not-an-id", "pack": pack, "offset": 0, "len": 10}]})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(
        &app,
        Method::POST,
        "/v1/locations",
        Some(runner),
        Some(json!({"lease": lease_id, "locations": [{"id": "11".repeat(32), "pack": "x".repeat((2 << 20) + 1), "offset": 0, "len": 10}]})),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    let object: ObjectId = id.parse().unwrap();
    let (pack, bytes, index) = encode_pack(&[(object, EntryKind::Block, b"ciphertext")]);
    store.insert_at(&pack_key(org, &pack), bytes, OffsetDateTime::now_utc());
    let (status, _) = call(
        &app,
        Method::POST,
        "/v1/locations",
        Some(runner),
        Some(json!({"lease": lease_id, "locations": [{
            "id": id,
            "pack": pack,
            "offset": index[0].offset,
            "len": index[0].len,
        }]})),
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

    // No credential issuer is wired: presigning says so.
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

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn read_only_api_rechecks_expiry_and_revocation(pool: PgPool) {
    let db = Db::from(pool.clone());
    let app = dwfs_app(DwfsState {
        db: db.clone(),
        signer: Some(Arc::new(LeaseSigner::new(SecretKey::generate()))),
        timing: LeaseTiming::default(),
        credentials: Some(Arc::new(ExactCredentials)),
        store: None,
        links: None,
    });
    let runner = SecretKey::generate().public();
    let org = Uuid::now_v7();
    sqlx::query("insert into auth.orgs (id, name) values ($1, 'ro-api')")
        .bind(org)
        .execute(&pool)
        .await
        .unwrap();
    let ws = catalog::create_workspace(&mut db.write().await.unwrap(), org, "ro-api")
        .await
        .unwrap();
    let (snapshot, bytes) = snapshot_object(None, 1, 3);
    let verified = dwfs_control::format::SnapshotObject::decode(&bytes).unwrap();
    sqlx::query(
        "insert into dwfs.snapshots \
         (id, org_id, lineage_id, workspace_id, branch_id, epoch, state, format_version, manifest_key, portable_at, \
          verified_at, verified_object_size, verified_object_digest, verified_manifest_digest, verified_body_digest) \
         values ($1, $2, $3, $4, $5, 1, 'portable', '1.0', $6, now(), now(), $7, $8, $9, $10)",
    )
    .bind(snapshot.as_str())
    .bind(org)
    .bind(ws.lineage)
    .bind(ws.workspace)
    .bind(ws.branch)
    .bind(format!("o/{org}/snap/{snapshot}"))
    .bind(verified.object_size as i64)
    .bind(verified.object_digest)
    .bind(verified.manifest_digest)
    .bind(verified.body_digest)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("update dwfs.branches set head = $2, epoch = 1 where id = $1")
        .bind(ws.branch)
        .bind(snapshot.as_str())
        .execute(&pool)
        .await
        .unwrap();
    let grant_expires = OffsetDateTime::now_utc() + time::Duration::seconds(30);
    catalog::grant(
        &mut db.write().await.unwrap(),
        ws.workspace,
        &runner.to_string(),
        LeaseMode::Ro,
        Some(grant_expires),
    )
    .await
    .unwrap();

    let (status, lease) = call(
        &app,
        Method::POST,
        "/v1/leases",
        Some(runner),
        Some(json!({"mode": "ro", "snapshot": snapshot})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{lease}");
    let lease_id = lease["id"].as_str().unwrap();
    let lease_expires = OffsetDateTime::parse(
        lease["expires_at"].as_str().unwrap(),
        &time::format_description::well_known::Rfc3339,
    )
    .unwrap();
    let credential_expires = OffsetDateTime::parse(
        lease["credentials"]["expires_at"].as_str().unwrap(),
        &time::format_description::well_known::Rfc3339,
    )
    .unwrap();
    assert!(credential_expires <= lease_expires && lease_expires <= grant_expires);

    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/v1/leases/{lease_id}/renew"),
        Some(runner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "a current grant renews normally");

    catalog::revoke_grant(
        &mut db.write().await.unwrap(),
        ws.workspace,
        &runner.to_string(),
    )
    .await
    .unwrap();
    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/v1/leases/{lease_id}/renew"),
        Some(runner),
        None,
    )
    .await;
    assert!(matches!(
        status,
        StatusCode::FORBIDDEN | StatusCode::CONFLICT
    ));
    let (status, _) = call(
        &app,
        Method::GET,
        &format!("/v1/snapshots/{snapshot}"),
        Some(runner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    catalog::grant(
        &mut db.write().await.unwrap(),
        ws.workspace,
        &runner.to_string(),
        LeaseMode::Ro,
        Some(OffsetDateTime::now_utc() + time::Duration::minutes(5)),
    )
    .await
    .unwrap();
    let (status, replacement) = call(
        &app,
        Method::POST,
        "/v1/leases",
        Some(runner),
        Some(json!({"mode": "ro", "snapshot": snapshot})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{replacement}");
    let replacement_id = replacement["id"].as_str().unwrap();
    sqlx::query("update dwfs.leases set expires_at = now() where id = $1")
        .bind(replacement_id.parse::<Uuid>().unwrap())
        .execute(&pool)
        .await
        .unwrap();
    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/v1/leases/{replacement_id}/renew"),
        Some(runner),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "an expired RO lease cannot renew"
    );
}

/// A commit from a thread's tool call writes its checkpoint link in the head
/// CAS's transaction (§14.5); the link keeps the snapshot while the call is
/// in Pi's log (§13.11).
#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn commits_write_checkpoint_links(pool: PgPool) {
    let db = Db::from(pool.clone());
    let store = Arc::new(MemoryStore::new());
    let app = dwfs_app(DwfsState {
        db: db.clone(),
        signer: Some(Arc::new(LeaseSigner::new(SecretKey::generate()))),
        timing: LeaseTiming::default(),
        credentials: None,
        store: Some(store.clone()),
        links: Some(Arc::new(ThreadLinks)),
    });
    let runner = SecretKey::generate().public();
    let (org, user, project, thread) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    for sql in [
        "insert into auth.orgs (id, name) values ($1, 'acme')",
        "insert into auth.users (id, name) values ($2, 'alice')",
        "insert into auth.projects (id, org_id, name) values ($3, $1, 'api')",
        "insert into threads.threads (id, project_id, acting_as, created_by, access) \
         values ($4, $3, $2, $2, 'full')",
    ] {
        sqlx::query(sql)
            .bind(org)
            .bind(user)
            .bind(project)
            .bind(thread)
            .execute(&pool)
            .await
            .unwrap();
    }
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
    let (_, lease) = call(
        &app,
        Method::POST,
        "/v1/leases",
        Some(runner),
        Some(json!({"mode": "rw", "branch": ws.branch})),
    )
    .await;
    let machine = Uuid::now_v7();
    let (s1, bytes) = snapshot_object(None, 1, 4);
    store.insert_at(&snapshot_key(org, &s1), bytes, OffsetDateTime::now_utc());
    let commit = |entry: &str, thread: Uuid| {
        json!({
            "lease": lease["id"],
            "expected_parent": null,
            "epoch": 1,
            "snapshot": s1.to_string(),
            "manifest_key": format!("o/{org}/snap/{s1}"),
            "checkpoint_link": {"thread": thread, "entry": entry, "machine": machine},
        })
    };
    let path = format!("/v1/branches/{}/commit", ws.branch);
    let (status, _) = call(
        &app,
        Method::POST,
        &path,
        Some(runner),
        Some(commit("7", thread)),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(
        &app,
        Method::POST,
        &path,
        Some(runner),
        Some(commit("1/7", Uuid::now_v7())),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, r) = call(
        &app,
        Method::POST,
        &path,
        Some(runner),
        Some(commit("1/7", thread)),
    )
    .await;
    assert_eq!(
        (status, r["outcome"].as_str()),
        (StatusCode::OK, Some("ok")),
        "{r}"
    );
    let links: Vec<(i64, i64, Uuid, String)> = sqlx::query_as(
        "select conversation_id, entry_id, machine_id, snapshot_id from threads.checkpoint_links \
          where thread_id = $1",
    )
    .bind(thread)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(links, [(1, 7, machine, s1.to_string())]);

    // A root while Pi's log has the call; not once the session lacks it.
    let roots = || {
        let db = db.clone();
        async move {
            let mut conn = db.read().await.unwrap();
            let opts = dwfs_control::gc::GcOptions {
                history_keep_last: 0,
                history_keep_age: std::time::Duration::ZERO,
                extra_roots: vec![anastro_db::threads::LINK_ROOTS.into()],
                ..Default::default()
            };
            sqlx::query("update dwfs.branches set retired_at = now() where id = $1")
                .bind(ws.branch)
                .execute(&mut *conn)
                .await
                .unwrap();
            sqlx::query("update dwfs.leases set released_at = now()")
                .execute(&mut *conn)
                .await
                .unwrap();
            dwfs_control::gc::roots(&mut conn, org, &opts)
                .await
                .unwrap()
        }
    };
    assert!(roots().await.contains(s1.as_str()), "no session yet");
    let session = Uuid::now_v7();
    sqlx::query("insert into pi.sessions (id) values ($1)")
        .bind(session)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "insert into pi.threads (thread_id, session_id, conversation_id, project_id, access) \
         values ($1, $2, 1, $3, 'full')",
    )
    .bind(thread)
    .bind(session)
    .bind(project)
    .execute(&pool)
    .await
    .unwrap();
    assert!(roots().await.is_empty(), "the session has no task 7");
    sqlx::query(
        "insert into pi.tasks (session_id, id, conversation_id, kind, status, abort_requested, background, record) \
         values ($1, 7, 1, 'tool', 'terminal', false, false, '{}')",
    )
    .bind(session)
    .execute(&pool)
    .await
    .unwrap();
    assert!(roots().await.contains(s1.as_str()));

    // A person's change is linked at its activity entry, or at the
    // submission that places it (§14.5): roots while the log has either.
    sqlx::query("delete from pi.tasks where session_id = $1")
        .bind(session)
        .execute(&pool)
        .await
        .unwrap();
    assert!(roots().await.is_empty(), "nothing in the log at 7");
    for (insert, delete) in [
        (
            "insert into pi.entries (session_id, id, conversation_id, commit_seq, record) values ($1, 7, 1, 1, '{}')",
            "delete from pi.entries where session_id = $1",
        ),
        (
            "insert into pi.submissions (session_id, id, conversation_id, status, record) values ($1, 7, 1, 'queued', '{}')",
            "delete from pi.submissions where session_id = $1",
        ),
    ] {
        sqlx::query(insert)
            .bind(session)
            .execute(&pool)
            .await
            .unwrap();
        assert!(roots().await.contains(s1.as_str()), "{insert}");
        sqlx::query(delete)
            .bind(session)
            .execute(&pool)
            .await
            .unwrap();
    }
    sqlx::query(
        "insert into pi.tasks (session_id, id, conversation_id, kind, status, abort_requested, background, record) \
         values ($1, 7, 1, 'tool', 'terminal', false, false, '{}')",
    )
    .bind(session)
    .execute(&pool)
    .await
    .unwrap();

    // The snapshot row can't go while the link names it.
    let deleted = sqlx::query("delete from dwfs.snapshots where id = $1")
        .bind(s1.as_str())
        .execute(&pool)
        .await;
    assert!(
        matches!(&deleted, Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some("23503")),
        "{deleted:?}"
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn peer_reads_recheck_org_runner_grant_and_writer_epoch(pool: PgPool) {
    let db = Db::from(pool.clone());
    let org = Uuid::now_v7();
    sqlx::query("insert into auth.orgs(id,name) values($1,'peers')")
        .bind(org)
        .execute(&pool)
        .await
        .unwrap();
    let (a, b) = (
        SecretKey::generate().public(),
        SecretKey::generate().public(),
    );
    let signer = Arc::new(LeaseSigner::new(SecretKey::generate()));
    let app = dwfs_app(DwfsState {
        db: db.clone(),
        signer: Some(signer.clone()),
        timing: LeaseTiming::default(),
        credentials: None,
        store: None,
        links: None,
    });
    let mut conn = db.write().await.unwrap();
    let ws = catalog::create_workspace(&mut conn, org, "peer")
        .await
        .unwrap();
    for peer in [a, b] {
        catalog::grant(
            &mut conn,
            ws.workspace,
            &peer.to_string(),
            LeaseMode::Rw,
            None,
        )
        .await
        .unwrap();
    }
    let l = catalog::acquire_lease(
        &mut conn,
        &a.to_string(),
        &catalog::Target::Branch(ws.branch),
        LeaseMode::Rw,
        LeaseTiming::default(),
    )
    .await
    .unwrap();
    drop(conn);
    let token = signer.sign(&l.claims(OffsetDateTime::now_utc()));
    let body = json!({"token":token,"peer":a.to_string(),"org":org});
    let request = |body: Value| {
        call(
            &app,
            Method::POST,
            "/v1/leases/authorize-peer",
            Some(b),
            Some(body),
        )
    };
    assert_eq!(request(body.clone()).await.0, StatusCode::NO_CONTENT);
    let mut wrong = body.clone();
    wrong["peer"] = json!(b.to_string());
    assert_eq!(request(wrong).await.0, StatusCode::FORBIDDEN);
    let mut wrong = body.clone();
    wrong["org"] = json!(Uuid::now_v7());
    assert_eq!(request(wrong).await.0, StatusCode::FORBIDDEN);
    sqlx::query("update dwfs.branches set epoch=epoch+1 where id=$1")
        .bind(ws.branch)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(request(body.clone()).await.0, StatusCode::FORBIDDEN);
    sqlx::query("update dwfs.branches set epoch=epoch-1 where id=$1")
        .bind(ws.branch)
        .execute(&pool)
        .await
        .unwrap();
    catalog::revoke_grant(&mut db.write().await.unwrap(), ws.workspace, &a.to_string())
        .await
        .unwrap();
    assert_eq!(request(body).await.0, StatusCode::FORBIDDEN);
}
