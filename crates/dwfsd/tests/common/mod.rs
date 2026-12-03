#![allow(dead_code)]

//! A control plane in memory: the catalog's lease, CAS and portability
//! rules as `dwfs/1` states them, a `local` store, and a key provider
//! whose wrapped keys are the keys themselves.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anastro_agent_proto::dwfs_key::{UnwrapRequest, UnwrapResponse, UnwrappedKey};
use anastro_api_types::dwfs::{
    CheckpointLink, CommitOutcome, CommitResult, CommitSnapshot, Location, Locations,
    LookupLocations, PresignPuts, RegisterLocations, Snapshot, SnapshotState,
};
use anastro_dwfs_engine::Owner;
use anastro_dwfs_engine::pack::PackSize;
use anastro_dwfs_engine::volume::CacheLimits;
use anastro_dwfsd::control::{ControlPlane, Lease, Put, Status};
use anastro_dwfsd::runner::{Attached, Frontend, Settings};
use axum::http::StatusCode;
use data_encoding::BASE64;
use time::OffsetDateTime;
use uuid::Uuid;

pub struct Snap {
    pub parent: Option<String>,
    pub portable: bool,
}

#[derive(Default)]
pub struct State {
    pub head: Option<String>,
    pub epoch: i64,
    /// id -> (epoch, released)
    pub leases: HashMap<Uuid, (i64, bool)>,
    pub snapshots: HashMap<String, Snap>,
    pub links: Vec<(String, CheckpointLink)>,
    pub locations: HashMap<String, Location>,
    /// Commits and renewals fail as if the control plane were away.
    pub away: bool,
    pub stall_renew: bool,
    pub ro_leases: u32,
    /// No snapshot is made Portable while this is set.
    pub hold_portable: bool,
}

pub struct Fake {
    pub org: Uuid,
    pub workspace: Uuid,
    pub lineage: Uuid,
    pub branch: Uuid,
    pub bucket: PathBuf,
    pub lmk: [u8; 32],
    pub ock: [u8; 32],
    pub state: Mutex<State>,
}

impl Fake {
    pub fn new(bucket: &Path) -> Arc<Self> {
        Arc::new(Self {
            org: Uuid::new_v4(),
            workspace: Uuid::new_v4(),
            lineage: Uuid::new_v4(),
            branch: Uuid::new_v4(),
            bucket: bucket.to_owned(),
            lmk: rand32(),
            ock: rand32(),
            state: Mutex::default(),
        })
    }

    pub fn spec(&self) -> anastro_agent_proto::WorkspaceSpec {
        anastro_agent_proto::WorkspaceSpec {
            org: self.org,
            workspace: self.workspace,
            branch: self.branch,
        }
    }

    pub fn head(&self) -> Option<String> {
        self.state.lock().unwrap().head.clone()
    }

    pub fn portable(&self, id: &str) -> bool {
        self.state
            .lock()
            .unwrap()
            .snapshots
            .get(id)
            .is_some_and(|s| s.portable)
    }

    pub fn released(&self) -> bool {
        self.state.lock().unwrap().leases.values().all(|l| l.1)
    }

    /// Another runner takes the branch (§13.7 fencing).
    pub fn fence(&self) {
        let mut st = self.state.lock().unwrap();
        st.epoch += 1;
    }

    fn lease(&self, id: Uuid, epoch: i64, head: Option<String>) -> Lease {
        serde_json::from_value(serde_json::json!({
            "id": id, "mode": "rw", "epoch": epoch, "org": self.org,
            "workspace": self.workspace, "lineage": self.lineage, "branch": self.branch,
            "snapshot": head, "expires_at": "2099-01-01T00:00:00Z", "token": "token",
            "credentials": {
                "provider": "local", "path": self.bucket, "prefix": format!("o/{}/", self.org),
                "expires_at": "2099-01-01T00:00:00Z",
            },
            "renew_every_secs": 1, "pause_after_secs": 2,
            "wrapped_lmk": BASE64.encode(&self.lmk),
            "wrapped_ock": BASE64.encode(&self.ock),
        }))
        .unwrap()
    }

    fn current(st: &State, lease: Uuid) -> anyhow::Result<i64> {
        match st.leases.get(&lease) {
            Some((e, false)) if *e == st.epoch => Ok(*e),
            _ => Err(refuse(StatusCode::CONFLICT, "fenced")),
        }
    }

    fn object(&self, kind: &str, id: &str) -> PathBuf {
        self.bucket
            .join(format!("o/{}", self.org))
            .join(kind)
            .join(id)
    }
}

fn rand32() -> [u8; 32] {
    let mut k = [0u8; 32];
    k[..16].copy_from_slice(Uuid::new_v4().as_bytes());
    k[16..].copy_from_slice(Uuid::new_v4().as_bytes());
    k
}

fn refuse(code: StatusCode, detail: &str) -> anyhow::Error {
    Status {
        code,
        detail: detail.into(),
    }
    .into()
}

#[async_trait::async_trait]
impl ControlPlane for Fake {
    async fn acquire(&self, branch: Uuid) -> anyhow::Result<Lease> {
        assert_eq!(branch, self.branch);
        let mut st = self.state.lock().unwrap();
        st.epoch += 1;
        let id = Uuid::new_v4();
        for l in st.leases.values_mut() {
            l.1 = true;
        }
        let epoch = st.epoch;
        st.leases.insert(id, (epoch, false));
        Ok(self.lease(id, epoch, st.head.clone()))
    }

    async fn acquire_ro(&self, snapshot: &str) -> anyhow::Result<Lease> {
        let mut st = self.state.lock().unwrap();
        if !st.snapshots.get(snapshot).is_some_and(|s| s.portable) {
            return Err(refuse(StatusCode::CONFLICT, "not portable"));
        }
        let id = Uuid::new_v4();
        st.leases.insert(id, (0, false));
        st.ro_leases += 1;
        let mut l = self.lease(id, 0, Some(snapshot.into()));
        l.mode = anastro_api_types::dwfs::LeaseMode::Ro;
        l.branch = None;
        l.wrapped_ock = None;
        Ok(l)
    }

    async fn renew(&self, lease: Uuid) -> anyhow::Result<Lease> {
        let stalled = self.state.lock().unwrap().stall_renew;
        if stalled {
            std::future::pending::<()>().await;
        }
        let st = self.state.lock().unwrap();
        if st.away {
            anyhow::bail!("unreachable");
        }
        let epoch = Self::current(&st, lease)?;
        Ok(self.lease(lease, epoch, st.head.clone()))
    }

    async fn release(&self, lease: Uuid) -> anyhow::Result<()> {
        if let Some(l) = self.state.lock().unwrap().leases.get_mut(&lease) {
            l.1 = true;
        }
        Ok(())
    }

    async fn presign(&self, lease: Uuid, req: &PresignPuts) -> anyhow::Result<Vec<Put>> {
        Self::current(&self.state.lock().unwrap(), lease)?;
        Ok(req
            .packs
            .iter()
            .map(|p| ("packs", p))
            .chain(req.snapshots.iter().map(|s| ("snap", s)))
            .map(|(k, id)| Put {
                url: format!("file://{}", self.object(k, id).display()),
                headers: Default::default(),
            })
            .collect())
    }

    async fn commit(&self, branch: Uuid, req: &CommitSnapshot) -> anyhow::Result<CommitResult> {
        assert_eq!(branch, self.branch);
        let mut st = self.state.lock().unwrap();
        if st.away {
            anyhow::bail!("unreachable");
        }
        assert_eq!(
            req.manifest_key,
            format!("o/{}/snap/{}", self.org, req.snapshot)
        );
        let fenced = Self::current(&st, req.lease).is_err() || req.epoch != st.epoch;
        let committed = st.snapshots.contains_key(&req.snapshot);
        let outcome = if committed && st.head.as_ref() == Some(&req.snapshot) {
            CommitOutcome::Ok
        } else if fenced {
            CommitOutcome::Fenced
        } else if st.head != req.expected_parent {
            CommitOutcome::Conflict
        } else {
            st.snapshots.insert(
                req.snapshot.clone(),
                Snap {
                    parent: req.expected_parent.clone(),
                    portable: false,
                },
            );
            st.head = Some(req.snapshot.clone());
            CommitOutcome::Ok
        };
        if outcome == CommitOutcome::Ok
            && let Some(l) = &req.checkpoint_link
        {
            st.links.push((req.snapshot.clone(), l.clone()));
        }
        Ok(CommitResult {
            outcome,
            head: st.head.clone(),
            epoch: st.epoch,
        })
    }

    async fn register(&self, req: &RegisterLocations) -> anyhow::Result<()> {
        let mut st = self.state.lock().unwrap();
        Self::current(&st, req.lease)?;
        for l in &req.locations {
            assert!(
                self.object("packs", &l.pack).exists(),
                "registered before upload"
            );
            st.locations.insert(l.id.clone(), l.clone());
        }
        Ok(())
    }

    async fn lookup(&self, req: &LookupLocations) -> anyhow::Result<Locations> {
        let st = self.state.lock().unwrap();
        Ok(Locations {
            locations: req
                .ids
                .iter()
                .filter_map(|i| st.locations.get(i).cloned())
                .collect(),
        })
    }

    async fn snapshot(&self, id: &str) -> anyhow::Result<Snapshot> {
        let st = self.state.lock().unwrap();
        let s = st
            .snapshots
            .get(id)
            .ok_or_else(|| refuse(StatusCode::NOT_FOUND, "no snapshot"))?;
        Ok(Snapshot {
            id: id.into(),
            parent: s.parent.clone(),
            epoch: 1,
            state: if s.portable {
                SnapshotState::Portable
            } else {
                SnapshotState::Sealed
            },
            format_version: "1.0".into(),
            manifest_key: String::new(),
            org: self.org,
            workspace: self.workspace,
            lineage: self.lineage,
            branch: Some(self.branch),
            created_at: OffsetDateTime::now_utc(),
            committed_at: None,
            portable: s.portable,
            providers: vec![],
        })
    }

    async fn mark_portable(&self, id: &str, lease: Uuid) -> anyhow::Result<()> {
        let mut st = self.state.lock().unwrap();
        if st.leases.get(&lease).is_none_or(|l| l.1) {
            return Err(refuse(StatusCode::CONFLICT, "released"));
        }
        if st.hold_portable {
            return Err(refuse(StatusCode::SERVICE_UNAVAILABLE, "held"));
        }
        let parent = st.snapshots.get(id).and_then(|s| s.parent.clone());
        if let Some(p) = parent
            && !st.snapshots.get(&p).is_some_and(|s| s.portable)
        {
            return Err(refuse(StatusCode::CONFLICT, "parent isn't portable"));
        }
        if !self.object("snap", id).exists() {
            return Err(refuse(StatusCode::CONFLICT, "not uploaded"));
        }
        st.snapshots.get_mut(id).unwrap().portable = true;
        Ok(())
    }

    async fn unwrap(&self, req: &UnwrapRequest) -> anyhow::Result<UnwrapResponse> {
        assert_eq!(req.token, "token");
        Ok(UnwrapResponse {
            keys: req
                .keys
                .iter()
                .map(|k| UnwrappedKey {
                    kind: k.kind,
                    lineage: k.lineage,
                    key: k.wrapped.clone(),
                })
                .collect(),
        })
    }
}

/// No kernel: tests write through the volume.
pub struct Direct;

struct Nothing;

impl Attached for Nothing {
    fn sync(&self) -> anyhow::Result<()> {
        Ok(())
    }
    fn detach(&self) -> anyhow::Result<()> {
        Ok(())
    }
}

impl Frontend for Direct {
    fn prepare(&self, path: &Path) -> anyhow::Result<()> {
        std::fs::create_dir_all(path)?;
        Ok(())
    }
    fn attach(
        &self,
        _vol: Arc<anastro_dwfs_engine::Volume>,
        _path: &Path,
        _name: &str,
    ) -> anyhow::Result<Arc<dyn Attached>> {
        Ok(Arc::new(Nothing))
    }
}

pub fn settings(state: &Path) -> Settings {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    Settings {
        state_dir: state.to_owned(),
        cache: CacheLimits {
            memory_bytes: 8 << 20,
            disk_bytes: 64 << 20,
        },
        owner: Owner { uid: 0, gid: 0 },
        pack_size: PackSize::default(),
    }
}

pub async fn until(what: &str, mut f: impl FnMut() -> bool) {
    for _ in 0..200 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}
