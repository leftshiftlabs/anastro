//! The runner against the real control plane, on real Postgres: `apid`'s
//! `dwfs/1` and `keyd`'s `dwfs-key/1` routers behind a stand-in for the host
//! agent's upstream socket, which marks each request with its host's
//! endpoint as the iroh transport would. Leases, real lease tokens and
//! wrapped keys, the head CAS with a checkpoint link, presigned uploads to a
//! `local` store, `MarkPortable`, release on unmount, and another host
//! mounting the head. Writes go through the volume (no kernel).
//!
//! Needs Postgres: `just db-up`, then DATABASE_URL (set by `just test`).

mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anastro_agent_proto::CheckpointLink;
use anastro_agent_proto::dwfsd::{MountRequest, UPSTREAM_DWFS, UPSTREAM_KEY};
use anastro_api::dwfs::DwfsState;
use anastro_api::dwfs_app;
use anastro_api_types::dwfs::{LeaseMode, SnapshotState, TempCredentials};
use anastro_db::{Db, PgPool};
use anastro_dwfs_engine::Volume;
use anastro_dwfs_engine::model::{Kind, ROOT_INO};
use anastro_dwfsd::control::{ControlPlane, Upstream};
use anastro_dwfsd::runner::Runner;
use anastro_iroh_transport::{EndpointId, Peer, SecretKey};
use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::response::{IntoResponse, Response};
use common::{Direct, settings};
use dwfs_control::catalog::{self, LeaseTiming, LinkWriter};
use dwfs_control::store::{Credentials, LocalStore};
use dwfs_control::token::LeaseSigner;
use http_body_util::BodyExt;
use time::OffsetDateTime;
use tower::ServiceExt;
use uuid::Uuid;

const SIGNING_KEY: &str = "4242424242424242424242424242424242424242424242424242424242424242";

/// A `local` store's issuer: presigned PUTs are `file://` paths.
struct LocalCredentials(PathBuf);

#[async_trait::async_trait]
impl Credentials for LocalCredentials {
    async fn read_only(
        &self,
        org: Uuid,
        expires_at: OffsetDateTime,
    ) -> anyhow::Result<TempCredentials> {
        // `dwfs/1`'s credentials are S3's only; the upstream stand-in swaps
        // in the `local` shape the runner reads (`storage::TempCredentials`).
        Ok(TempCredentials {
            endpoint: "unused".into(),
            bucket: "unused".into(),
            prefix: format!("o/{org}/"),
            access_key_id: "unused".into(),
            secret_access_key: "unused".into(),
            session_token: None,
            expires_at,
        })
    }

    async fn presign_put(&self, key: &str, _: OffsetDateTime) -> anyhow::Result<String> {
        Ok(format!("file://{}", self.0.join(key).display()))
    }
}

#[derive(Default)]
struct Links(Mutex<Vec<(String, anastro_api_types::dwfs::CheckpointLink)>>);

impl LinkWriter for Links {
    fn write<'a>(
        &'a self,
        _: &'a mut sqlx::PgConnection,
        snapshot: &'a dwfs_control::ids::SnapshotId,
        link: &'a anastro_api_types::dwfs::CheckpointLink,
    ) -> futures::future::BoxFuture<'a, Result<(), sqlx::Error>> {
        self.0
            .lock()
            .unwrap()
            .push((snapshot.to_string(), link.clone()));
        Box::pin(async { Ok(()) })
    }
}

/// The host agent's upstream socket for one host: `/dwfs/1/…` to `apid`,
/// `/dwfs-key/1/…` to `keyd`, as `peer`.
fn upstream(socket: &Path, peer: EndpointId, dwfs: Router, keyd: Router, bucket: PathBuf) {
    let app = Router::new().fallback(move |req: Request| {
        let (dwfs, keyd, bucket) = (dwfs.clone(), keyd.clone(), bucket.clone());
        async move {
            let (mut parts, body) = req.into_parts();
            let path = parts.uri.path().to_owned();
            let (app, rest) = if let Some(rest) = path.strip_prefix(UPSTREAM_DWFS) {
                (dwfs, rest.to_owned())
            } else if let Some(rest) = path.strip_prefix(UPSTREAM_KEY) {
                (keyd, rest.to_owned())
            } else {
                return axum::http::StatusCode::NOT_FOUND.into_response();
            };
            let lease = rest.starts_with("/v1/leases") && !rest.ends_with("/presign");
            parts.uri = rest.parse().unwrap();
            parts.extensions.insert(Peer(peer));
            let resp = app.oneshot(Request::from_parts(parts, body)).await.unwrap();
            if !lease || !resp.status().is_success() {
                return resp;
            }
            let (parts, body) = resp.into_parts();
            let bytes = body.collect().await.unwrap().to_bytes();
            let Ok(mut v) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
                return Response::from_parts(parts, Body::from(bytes));
            };
            if let Some(c) = v.get_mut("credentials").filter(|c| !c.is_null()) {
                *c = serde_json::json!({
                    "provider": "local",
                    "path": bucket.display().to_string(),
                    "prefix": c["prefix"],
                    "expires_at": c["expires_at"],
                });
            }
            let mut parts = parts;
            parts.headers.remove(axum::http::header::CONTENT_LENGTH);
            Response::from_parts(parts, Body::from(v.to_string()))
        }
    });
    let listener = tokio::net::UnixListener::bind(socket).unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
}

async fn write(vol: Arc<Volume>, name: &'static str, data: &'static [u8]) {
    tokio::task::spawn_blocking(move || {
        let ino = vol
            .create(ROOT_INO, name.as_bytes(), Kind::File, 0o644)?
            .ino;
        vol.write(ino, 0, data).map(drop)
    })
    .await
    .unwrap()
    .unwrap()
}

async fn read(vol: Arc<Volume>, name: &'static str) -> Vec<u8> {
    tokio::task::spawn_blocking(move || {
        let a = vol.lookup(ROOT_INO, name.as_bytes())?;
        vol.read(a.ino, 0, a.size as u32)
    })
    .await
    .unwrap()
    .unwrap()
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_workspace_through_apid_and_keyd(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let bucket = dir.path().join("bucket");
    std::fs::create_dir_all(&bucket).unwrap();
    let db = Db::from(pool.clone());
    let links = Arc::new(Links::default());
    let dwfs = dwfs_app(DwfsState {
        db: db.clone(),
        signer: Some(Arc::new(LeaseSigner::parse(SIGNING_KEY).unwrap())),
        timing: LeaseTiming::default(),
        credentials: Some(Arc::new(LocalCredentials(bucket.clone()))),
        store: Some(Arc::new(LocalStore::new(&bucket))),
        links: Some(links.clone()),
    });
    let keyd = anastro_keyd::Keyd::new(
        db.clone(),
        anastro_keyd::Key::from_hex(&"07".repeat(32)).unwrap(),
        anastro_agent_proto::lease::LeaseSigner::from_hex(SIGNING_KEY)
            .unwrap()
            .verifier(),
    );

    let org = Uuid::now_v7();
    sqlx::query("insert into auth.orgs (id, name) values ($1, 'acme')")
        .bind(org)
        .execute(&pool)
        .await
        .unwrap();
    let (a, b) = (
        SecretKey::generate().public(),
        SecretKey::generate().public(),
    );
    let ws = {
        let mut conn = db.write().await.unwrap();
        let ws = catalog::create_workspace(&mut conn, org, "dwfsd")
            .await
            .unwrap();
        for runner in [a, b] {
            catalog::grant(
                &mut conn,
                ws.workspace,
                &runner.to_string(),
                LeaseMode::Rw,
                None,
            )
            .await
            .unwrap();
        }
        ws
    };
    // keyd fills the catalog's wrapped OCK and LMK.
    keyd.sweep().await.unwrap();

    let host = |name: &str, peer| {
        let socket = dir.path().join(format!("{name}.sock"));
        upstream(
            &socket,
            peer,
            dwfs.clone(),
            anastro_keyd::runner_app(keyd.clone()),
            bucket.clone(),
        );
        let cp = Arc::new(Upstream::new(&socket));
        let runner = Runner::new(
            cp.clone(),
            Arc::new(Direct),
            settings(&dir.path().join(name)),
        );
        (cp, runner)
    };
    let (cp, host_a) = host("a", a);
    let (_, host_b) = host("b", b);
    let spec = anastro_agent_proto::WorkspaceSpec {
        org,
        workspace: ws.workspace,
        branch: ws.branch,
    };
    let req = |name: &str| MountRequest {
        workspace: spec.clone(),
        path: dir.path().join(name).join("mnt").display().to_string(),
    };

    let machine = Uuid::new_v4();
    let m = host_a.mount(machine, req("a")).await.unwrap();
    assert_eq!((m.branch, m.epoch, m.head), (ws.branch, 1, None));
    write(host_a.volume(machine).unwrap(), "hello", b"from a").await;
    let link = CheckpointLink {
        thread: Uuid::new_v4(),
        entry: "e/1".into(),
        machine,
    };
    let c1 = host_a.checkpoint(machine, Some(link)).await.unwrap();
    assert_eq!(links.0.lock().unwrap()[0].0, c1.snapshot);

    let portable = |id: String| {
        let cp = cp.clone();
        async move { cp.snapshot(&id).await.unwrap().state == SnapshotState::Portable }
    };
    for _ in 0..100 {
        if portable(c1.snapshot.clone()).await {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(portable(c1.snapshot.clone()).await);

    write(host_a.volume(machine).unwrap(), "later", b"at unmount").await;
    let last = host_a.unmount(machine, true).await.unwrap().unwrap();
    assert_eq!(last.parent.as_deref(), Some(c1.snapshot.as_str()));
    let released = || {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "select count(*) from dwfs.leases where released_at is null",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
                == 0
        }
    };
    for _ in 0..100 {
        if released().await {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(released().await, "host a's lease is still held");
    assert!(portable(last.snapshot.clone()).await);

    // Another host mounts the head from the store.
    let m = host_b.mount(machine, req("b")).await.unwrap();
    assert_eq!(
        (m.epoch, m.head.as_deref()),
        (2, Some(last.snapshot.as_str()))
    );
    let vol = host_b.volume(machine).unwrap();
    assert_eq!(read(vol.clone(), "hello").await, b"from a");
    assert_eq!(read(vol, "later").await, b"at unmount");
    host_b.unmount(machine, false).await.unwrap();
}
