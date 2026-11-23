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

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anastro_agent_proto::CheckpointLink;
use anastro_agent_proto::dwfsd::{MountRequest, UPSTREAM_DWFS, UPSTREAM_KEY};
use anastro_api::dwfs::DwfsState;
use anastro_api::dwfs_app;
use anastro_api_types::dwfs::{LeaseMode, PresignPuts, SnapshotState, TempCredentials};
use anastro_db::{Db, PgPool};
use anastro_dwfs_engine::Volume;
use anastro_dwfs_engine::model::{Kind, ROOT_INO};
use anastro_dwfsd::control::{ControlPlane, Upstream};
use anastro_dwfsd::runner::Runner;
use anastro_iroh_transport::{EndpointId, Peer, SecretKey};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::response::IntoResponse;
use common::{Direct, settings};
use dwfs_control::catalog::{self, LeaseTiming, LinkWriter};
use dwfs_control::store::{Credentials, LocalStore, Presigned};
use dwfs_control::token::LeaseSigner;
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
        // What `objstore::Minter` gives for a `local` store.
        Ok(TempCredentials {
            endpoint: format!("file://{}", self.0.display()),
            bucket: String::new(),
            prefix: format!("o/{org}/"),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            session_token: None,
            expires_at,
            region: "auto".into(),
            path_style: false,
        })
    }

    async fn presign_put(&self, key: &str, _: OffsetDateTime) -> anyhow::Result<Presigned> {
        Ok(Presigned {
            url: format!("file://{}", self.0.join(key).display()),
            headers: Default::default(),
        })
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
fn upstream(
    socket: &Path,
    peer: EndpointId,
    dwfs: Router,
    keyd: Router,
    peers: Arc<Mutex<HashMap<String, Router>>>,
    block: Arc<AtomicBool>,
) {
    let app = Router::new().fallback(move |req: Request| {
        let (dwfs, keyd, peers, block) = (dwfs.clone(), keyd.clone(), peers.clone(), block.clone());
        async move {
            let (mut parts, mut body) = req.into_parts();
            let path = parts.uri.path().to_owned();
            if path.ends_with("/presign") && block.load(Ordering::SeqCst) {
                let bytes = to_bytes(body, 1 << 20).await.unwrap();
                let presign: PresignPuts = serde_json::from_slice(&bytes).unwrap();
                if !presign.packs.is_empty() {
                    return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
                }
                body = Body::from(bytes);
            }
            let (app, rest) = if let Some(route) = path.strip_prefix("/dwfs-peer/1/") {
                let (ticket, rest) = route.split_once('/').unwrap();
                let id = ticket.split('@').next().unwrap();
                let app = peers.lock().unwrap().get(id).cloned().unwrap();
                (app, format!("/{rest}"))
            } else if let Some(rest) = path.strip_prefix(UPSTREAM_DWFS) {
                (dwfs, rest.to_owned())
            } else if let Some(rest) = path.strip_prefix(UPSTREAM_KEY) {
                (keyd, rest.to_owned())
            } else {
                return axum::http::StatusCode::NOT_FOUND.into_response();
            };
            parts.uri = rest.parse().unwrap();
            parts.extensions.insert(Peer(peer));
            app.oneshot(Request::from_parts(parts, body)).await.unwrap()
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
    workspace(pool, false).await;
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn peer_handoff_transfers_unuploaded_data_and_upload_duty(pool: PgPool) {
    workspace(pool, true).await;
}

async fn workspace(pool: PgPool, handoff: bool) {
    let peers = Arc::new(Mutex::new(HashMap::new()));
    let block = Arc::new(AtomicBool::new(false));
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
    // The thread a checkpoint link names (§14.5).
    let thread = Uuid::now_v7();
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "insert into auth.users (id, name) values ('{thread}', 'alice');
         insert into auth.projects (id, org_id, name) values ('{thread}', '{org}', 'api');
         insert into threads.threads (id, project_id, acting_as, created_by, access)
             values ('{thread}', '{thread}', '{thread}', '{thread}', 'full');"
    )))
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
            peers.clone(),
            if peer == a {
                block.clone()
            } else {
                Arc::new(AtomicBool::new(false))
            },
        );
        let cp = Arc::new(Upstream::new(&socket));
        let runner = Runner::new(
            cp.clone(),
            Arc::new(Direct),
            settings(&dir.path().join(name)),
        );
        if handoff {
            let peer_client = Arc::new(anastro_dwfsd::peer::PeerClient::new(&socket));
            runner.enable_peers(peer_client.clone());
            peers.lock().unwrap().insert(
                peer.to_string(),
                anastro_dwfsd::peer::router(runner.clone(), peer_client),
            );
        }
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
        staged: false,
    };

    let machine = Uuid::new_v4();
    let m = host_a.mount(machine, req("a")).await.unwrap();
    assert_eq!((m.branch, m.epoch, m.head), (ws.branch, 1, None));
    write(host_a.volume(machine).unwrap(), "hello", b"from a").await;
    let link = CheckpointLink {
        thread,
        entry: "1/1".into(),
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
    let locations_before_handoff: i64 =
        sqlx::query_scalar("select count(*) from dwfs.locations where org_id = $1")
            .bind(org)
            .fetch_one(&pool)
            .await
            .unwrap();

    if handoff {
        let ha = Uuid::now_v7();
        let hb = Uuid::now_v7();
        for (id, endpoint, node, addr) in
            [(ha, a, "a", "10.0.0.1:7446"), (hb, b, "b", "10.0.0.2:7446")]
        {
            sqlx::query(
                "insert into machines.hosts(id,node,endpoint_id,inventory) values($1,$2,$3,$4)",
            )
            .bind(id)
            .bind(node)
            .bind(endpoint.to_string())
            .bind(serde_json::json!({"addrs":[addr]}))
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::query("insert into machines.machines(id,project_id,name,owner_id,creator_kind,creator_id,environment,cpus,memory_bytes,disk_bytes,workspace_id,branch_id,host_id,move_from,move_to) values($1,$2,'moving',$2,'user',$2,'{}',1,1048576,1048576,$3,$4,$5,$5,$6)")
            .bind(machine).bind(thread).bind(ws.workspace).bind(ws.branch).bind(ha).bind(hb).execute(&pool).await.unwrap();
        block.store(true, Ordering::SeqCst);
    }
    static LARGE: [u8; 131072] = [13; 131072];
    if handoff {
        write(host_a.volume(machine).unwrap(), "large", &LARGE).await;
    }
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
    assert_eq!(
        portable(last.snapshot.clone()).await,
        !handoff,
        "source did not upload the handed-over snapshot"
    );

    // Another host mounts the head from the store.
    let m = host_b.mount(machine, req("b")).await.unwrap();
    assert_eq!(
        (m.epoch, m.head.as_deref()),
        (2, Some(last.snapshot.as_str()))
    );
    let vol = host_b.volume(machine).unwrap();
    assert_eq!(read(vol.clone(), "hello").await, b"from a");
    assert_eq!(read(vol.clone(), "later").await, b"at unmount");
    if handoff {
        assert_eq!(read(vol, "large").await, LARGE);
    }
    if handoff {
        for _ in 0..100 {
            if portable(last.snapshot.clone()).await {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(
            portable(last.snapshot.clone()).await,
            "target completed inherited upload duty"
        );
        let locations_after_handoff: i64 =
            sqlx::query_scalar("select count(*) from dwfs.locations where org_id = $1")
                .bind(org)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(
            locations_after_handoff > locations_before_handoff,
            "target registered the transferred snapshot's authenticated pack index"
        );
        let (snapshot_epoch, snapshot_state): (i64, String) =
            sqlx::query_as("select epoch, state from dwfs.snapshots where id = $1")
                .bind(&last.snapshot)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(snapshot_epoch, 1, "handoff preserves the source epoch");
        assert_eq!(snapshot_state, "portable");
        sqlx::query("update machines.machines set move_to=null,move_from=null where id=$1")
            .bind(machine)
            .execute(&pool)
            .await
            .unwrap();
    }
    host_b.unmount(machine, false).await.unwrap();
}
