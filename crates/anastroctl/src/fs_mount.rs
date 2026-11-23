//! A workstation uses its own enrolled device for both authorization and DWFS leases.
use crate::remote::Session;
use anastro_agent_proto::dwfs_key::{UnwrapRequest, UnwrapResponse};
use anastro_api_types::dwfs::{
    CommitResult, CommitSnapshot, Locations, LookupLocations, PresignPuts, RegisterLocations,
    Snapshot,
};
use anastro_dwfsd::control::{ControlPlane, Lease, Put};
use anastro_iroh_transport::{DWFS_ALPN, Method};
use std::{
    path::Path,
    sync::{Arc, RwLock},
};

struct Workstation {
    session: Session,
    machine: uuid::Uuid,
}
impl Workstation {
    async fn authorize(&self) -> anyhow::Result<anastro_api_types::dwfs::WorkstationMount> {
        self.session
            .call(
                None,
                Method::PUT,
                &format!("/v1/machines/{}/mount/writable", self.machine),
                Some(&serde_json::json!({"confirmation":format!("take over {}", self.machine)})),
            )
            .await
    }
}
impl Workstation {
    async fn call<T: serde::de::DeserializeOwned>(
        &self,
        m: Method,
        p: &str,
        body: Option<serde_json::Value>,
    ) -> anyhow::Result<T> {
        self.session
            .call_on(DWFS_ALPN, None, m, p, body.as_ref())
            .await
    }
}
#[async_trait::async_trait]
impl ControlPlane for Workstation {
    async fn acquire(&self, branch: uuid::Uuid) -> anyhow::Result<anastro_dwfsd::control::Lease> {
        anyhow::ensure!(
            self.authorize().await?.ready,
            "waiting for the previous writer"
        );
        let lease: Lease = self
            .call(
                Method::POST,
                "/v1/leases",
                Some(serde_json::json!({"mode":"rw","branch":branch})),
            )
            .await?;
        if matches!(
            anastro_dwfsd::store::access(&lease)?,
            Some(anastro_dwfsd::store::Access::Local { .. })
        ) {
            self.release(lease.id).await?;
            anyhow::bail!(
                "a workstation mount requires an S3/R2 workspaces store; a node-local directory cannot be reached from this computer"
            );
        }
        Ok(lease)
    }
    async fn acquire_ro(&self, s: &str) -> anyhow::Result<anastro_dwfsd::control::Lease> {
        self.call(
            Method::POST,
            "/v1/leases",
            Some(serde_json::json!({"mode":"ro","snapshot":s})),
        )
        .await
    }
    async fn renew(&self, l: uuid::Uuid) -> anyhow::Result<anastro_dwfsd::control::Lease> {
        self.authorize().await?;
        self.call(Method::POST, &format!("/v1/leases/{l}/renew"), None)
            .await
    }
    async fn release(&self, l: uuid::Uuid) -> anyhow::Result<()> {
        self.call(Method::DELETE, &format!("/v1/leases/{l}"), None)
            .await
    }
    async fn presign(&self, lease: uuid::Uuid, req: &PresignPuts) -> anyhow::Result<Vec<Put>> {
        self.call(
            Method::POST,
            &format!("/v1/leases/{lease}/presign"),
            Some(serde_json::to_value(req)?),
        )
        .await
    }
    async fn commit(
        &self,
        branch: uuid::Uuid,
        req: &CommitSnapshot,
    ) -> anyhow::Result<CommitResult> {
        self.call(
            Method::POST,
            &format!("/v1/branches/{branch}/commit"),
            Some(serde_json::to_value(req)?),
        )
        .await
    }
    async fn register(&self, req: &RegisterLocations) -> anyhow::Result<()> {
        self.call(
            Method::POST,
            "/v1/locations",
            Some(serde_json::to_value(req)?),
        )
        .await
    }
    async fn lookup(&self, r: &LookupLocations) -> anyhow::Result<Locations> {
        self.call(
            Method::POST,
            "/v1/locations/lookup",
            Some(serde_json::to_value(r)?),
        )
        .await
    }
    async fn snapshot(&self, s: &str) -> anyhow::Result<Snapshot> {
        self.call(Method::GET, &format!("/v1/snapshots/{s}"), None)
            .await
    }
    async fn mark_portable(&self, id: &str, lease: uuid::Uuid) -> anyhow::Result<()> {
        self.call(
            Method::POST,
            &format!("/v1/snapshots/{id}/portable"),
            Some(serde_json::json!({"lease":lease})),
        )
        .await
    }
    async fn unwrap(&self, r: &UnwrapRequest) -> anyhow::Result<UnwrapResponse> {
        self.session
            .call_on(
                anastro_agent_proto::dwfs_key::KEY_ALPN,
                None,
                Method::POST,
                "/v1/unwrap",
                Some(&serde_json::to_value(r)?),
            )
            .await
    }
}

pub async fn mount(
    session: &Session,
    machine: &str,
    snapshot: &str,
    path: &Path,
) -> anyhow::Result<()> {
    use anastro_dwfs_engine::crypto::{KeyKind, KeyProvider, UnwrapRequest, VolumeKeys};
    use anastro_dwfs_engine::volume::{CacheLimits, DEFAULT_COMPACT_AT};
    use anastro_dwfs_engine::{Mode, Owner, Volume, VolumeOptions};
    use anastro_dwfsd::store::{self, Keyd, Renewed};
    use data_encoding::BASE64;
    let id = crate::machines::resolve(session, machine).await?;
    let base = snapshot.parse().map_err(anyhow::Error::msg)?;
    let path = std::fs::canonicalize(path)?;
    anyhow::ensure!(
        path.is_dir() && std::fs::read_dir(&path)?.next().is_none(),
        "mountpoint must be an existing empty directory"
    );
    anyhow::ensure!(
        !path.starts_with("/Volumes"),
        "choose a mountpoint outside /Volumes"
    );
    let authorize = || async {
        session
            .call::<()>(
                None,
                Method::POST,
                &format!("/v1/machines/{id}/mount"),
                Some(&serde_json::json!({"snapshot":snapshot})),
            )
            .await
    };
    authorize().await?;
    let cp: Arc<dyn ControlPlane> = Arc::new(Workstation {
        session: session.clone(),
        machine: id,
    });
    let lease = cp.acquire_ro(snapshot).await?;
    let lease_id = lease.id;
    let result=async {
        let wrapped=BASE64.decode(lease.wrapped_lmk.as_ref().ok_or_else(||anyhow::anyhow!("missing wrapped LMK"))?.as_bytes())?;
        let lmk=Keyd(cp.clone()).unwrap(UnwrapRequest{lease_token:&lease.token,kind:KeyKind::Lmk,org:lease.org,lineage:lease.lineage,wrapped:&wrapped}).await?;
        let access=store::access(&lease)?.ok_or_else(||anyhow::anyhow!("lease has no storage credentials"))?;
        if matches!(access,store::Access::Local{..}) { anyhow::bail!("a workstation mount needs an S3/R2 workspaces store; a node-local directory is not reachable from this computer"); }
        let renewed=match &access{store::Access::S3{credential,..}=>Some(Renewed::new(credential)),_=>None};
        let remote=store::remote(&access,lease.org,renewed.clone(),tokio::runtime::Handle::current())?;
        let cell=Arc::new(RwLock::new(lease.clone()));
        let locations=Arc::new(store::Locations{cp:cp.clone(),lease:cell.clone(),handle:tokio::runtime::Handle::current()});
        let state=std::env::home_dir().ok_or_else(||anyhow::anyhow!("no home directory"))?.join(".cache/anastro/dwfs");
        private_state(&state)?;
        let owner=Owner{uid:rustix::process::getuid().as_raw(),gid:rustix::process::getgid().as_raw()};
        let vol=Arc::new(tokio::task::spawn_blocking(move || Volume::mount(VolumeOptions{state_dir:state,org:lease.org,lineage:lease.lineage,mode:Mode::ReadOnly,base:Some(base),keys:VolumeKeys::new(&lmk,None),remote:Some(remote),locations:Some(locations),pack_size:Default::default(),cache:CacheLimits::default(),owner,compact_journal_at:DEFAULT_COMPACT_AT})).await??);
        #[cfg(target_os="macos")]
        let mut frontend=anastro_dwfs_frontends::nfs::mount(vol.clone(), &path, owner.uid).await?;
        #[cfg(target_os="linux")]
        let frontend={
            let volume=vol.clone();let mountpoint=path.clone();
            tokio::task::spawn_blocking(move||anastro_dwfs_frontends::fuse::mount(volume,&mountpoint,&anastro_dwfs_frontends::fuse::MountOptions{fs_name:"dwfs-workstation".into(),threads:4,allow_other:false})).await??
        };
        eprintln!("mounted {snapshot} at {} read-only; Ctrl-C to unmount",path.display());
        let result=loop {
            tokio::select! {
                r=tokio::signal::ctrl_c()=>break r.map_err(Into::into),
                _=tokio::time::sleep(std::time::Duration::from_secs(20))=>{
                    let next=async { authorize().await?; session.call_on(DWFS_ALPN, None, Method::POST, &format!("/v1/leases/{lease_id}/renew"),None).await }.await;
                    match next {
                        Ok(l)=>{if let (Some(r),Some(store::Access::S3{credential,..}))=(&renewed,store::access(&l)?){r.set(&credential);}*cell.write().expect("lease")=l;},
                        Err(e)=>break Err(e.context("mount authorization or renewal failed")),
                    }
                }
            }
        };
        #[cfg(target_os="macos")]
        frontend.unmount().await?;
        #[cfg(target_os="linux")]
        tokio::task::spawn_blocking(move||frontend.unmount()).await??;
        result
    }.await;
    let released = cp.release(lease_id).await;
    result.and(released)
}

/// The ordinary runner owns journals, seals, upload duty and epoch fencing here too.
pub async fn mount_writable(
    session: &Session,
    machine: &str,
    path: &Path,
    confirmation: &str,
) -> anyhow::Result<()> {
    use anastro_agent_proto::{WorkspaceSpec, dwfsd::MountRequest};
    use anastro_dwfsd::runner::{Runner, Settings};
    let id = crate::machines::resolve(session, machine).await?;
    anyhow::ensure!(
        confirmation == format!("take over {id}"),
        "--confirm must be 'take over {id}'"
    );
    let path = std::fs::canonicalize(path)?;
    anyhow::ensure!(
        path.is_dir() && std::fs::read_dir(&path)?.next().is_none(),
        "mountpoint must be an existing empty directory"
    );
    anyhow::ensure!(
        !path.starts_with("/Volumes"),
        "choose a mountpoint outside /Volumes"
    );
    let cp = Arc::new(Workstation {
        session: session.clone(),
        machine: id,
    });
    eprintln!("stopping machine {id}; waiting for its writer to checkpoint and release");
    let reserved = loop {
        let r = cp.authorize().await?;
        if r.ready {
            break r;
        }
        tokio::select! {
            r=tokio::signal::ctrl_c()=>{r?;return Ok(())},
            _=tokio::time::sleep(std::time::Duration::from_secs(2))=>{}
        }
    };
    let state = std::env::home_dir()
        .ok_or_else(|| anyhow::anyhow!("no home directory"))?
        .join(".cache/anastro/dwfs");
    private_state(&state)?;
    // A device's second CLI process must not fence the first while sharing its journal.
    let _state_lock = lock_state(&state, reserved.branch)?;
    let runner = Runner::new(
        cp.clone(),
        Arc::new(WorkstationFrontend {
            _handle: tokio::runtime::Handle::current(),
        }),
        Settings {
            state_dir: state,
            cache: Default::default(),
            owner: anastro_dwfs_engine::Owner {
                uid: rustix::process::getuid().as_raw(),
                gid: rustix::process::getgid().as_raw(),
            },
            pack_size: Default::default(),
        },
    );
    let spec = WorkspaceSpec {
        org: reserved.org,
        workspace: reserved.workspace,
        branch: reserved.branch,
    };
    runner
        .mount(
            id,
            MountRequest {
                workspace: spec,
                path: path.display().to_string(),
                staged: false,
            },
        )
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    eprintln!(
        "mounted live branch {} at {}; Ctrl-C to checkpoint, upload and unmount",
        reserved.branch,
        path.display()
    );
    // Renewals also reauthorize the current user. Stop serving as soon as fenced.
    loop {
        tokio::select! {
            r=tokio::signal::ctrl_c()=>{r?;break},
            _=tokio::time::sleep(std::time::Duration::from_secs(1))=>{
                if runner.get(id).is_some_and(|m|m.fenced) { eprintln!("mount fenced; preserving local state for recovery"); break }
            }
        }
    }
    // Unmount first, then seal, so accepted writes cannot miss the final checkpoint.
    let sealed = loop {
        match runner.unmount(id, true).await {
            Ok(sealed) => break sealed,
            Err(e) => {
                eprintln!(
                    "unmount failed: {e}; close files using the mount, then press Ctrl-C to retry; keeping the writer alive"
                );
                tokio::signal::ctrl_c().await?;
            }
        }
    };
    runner.finish_uploads(reserved.branch).await.map_err(|e|anyhow::anyhow!("{e}; local journal and packs are preserved; rerun this mount on this workstation before resuming the machine"))?;
    if let Some(sealed) = sealed {
        anyhow::ensure!(
            cp.snapshot(&sealed.snapshot).await?.portable,
            "final snapshot is not Portable; local state is preserved for recovery"
        );
    } else {
        anyhow::bail!(
            "writer was fenced; local state is preserved for recovery on this workstation"
        );
    }
    cp.session
        .call::<()>(
            None,
            Method::DELETE,
            &format!("/v1/machines/{id}/mount/writable"),
            None,
        )
        .await?;
    eprintln!("workspace is Portable; machine {id} remains stopped until you resume it");
    Ok(())
}

fn private_state(path: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

struct WorkstationFrontend {
    _handle: tokio::runtime::Handle,
}
impl anastro_dwfsd::runner::Frontend for WorkstationFrontend {
    fn prepare(&self, path: &Path) -> anyhow::Result<()> {
        anyhow::ensure!(
            path.is_dir() && std::fs::read_dir(path)?.next().is_none(),
            "mountpoint must be empty"
        );
        Ok(())
    }
    fn attach(
        &self,
        vol: Arc<anastro_dwfs_engine::Volume>,
        path: &Path,
        _name: &str,
    ) -> anyhow::Result<Arc<dyn anastro_dwfsd::runner::Attached>> {
        #[cfg(target_os = "macos")]
        let mount = self._handle.block_on(anastro_dwfs_frontends::nfs::mount(
            vol.clone(),
            path,
            rustix::process::getuid().as_raw(),
        ))?;
        #[cfg(target_os = "linux")]
        let mount = anastro_dwfs_frontends::fuse::mount(
            vol.clone(),
            path,
            &anastro_dwfs_frontends::fuse::MountOptions {
                fs_name: "dwfs-workstation".into(),
                threads: 4,
                allow_other: false,
            },
        )?;
        Ok(Arc::new(WorkstationAttached {
            mount: std::sync::Mutex::new(Some(mount)),
            #[cfg(target_os = "linux")]
            path: path.to_owned(),
            #[cfg(target_os = "macos")]
            handle: self._handle.clone(),
        }))
    }
}
struct WorkstationAttached {
    #[cfg(target_os = "macos")]
    mount: std::sync::Mutex<Option<anastro_dwfs_frontends::nfs::NfsMount>>,
    #[cfg(target_os = "linux")]
    mount: std::sync::Mutex<Option<anastro_dwfs_frontends::fuse::FuseMount>>,
    #[cfg(target_os = "linux")]
    path: std::path::PathBuf,
    #[cfg(target_os = "macos")]
    handle: tokio::runtime::Handle,
}
impl anastro_dwfsd::runner::Attached for WorkstationAttached {
    fn sync(&self) -> anyhow::Result<()> {
        #[cfg(target_os = "linux")]
        rustix::fs::syncfs(std::fs::File::open(&self.path)?)?;
        #[cfg(target_os = "macos")]
        anyhow::ensure!(
            std::process::Command::new("/bin/sync").status()?.success(),
            "sync failed"
        );
        Ok(())
    }
    fn detach(&self) -> anyhow::Result<()> {
        let mut guard = self.mount.lock().expect("mount");
        #[cfg(target_os = "macos")]
        if let Some(m) = guard.as_mut() {
            self.handle.block_on(m.unmount())?;
        }
        #[cfg(target_os = "linux")]
        if let Some(m) = guard.take() {
            m.unmount()?;
        }
        *guard = None;
        Ok(())
    }
}

struct StateLock(std::fs::File);
impl Drop for StateLock {
    fn drop(&mut self) {
        // Explicit unlock also releases fork-inherited descriptors before exec.
        let _ = self.0.unlock();
    }
}
fn lock_state(state: &Path, branch: uuid::Uuid) -> anyhow::Result<StateLock> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(state.join(format!("workstation-{branch}.lock")))?;
    file.try_lock().map_err(|e| {
        anyhow::anyhow!("this branch is already mounted by another local process: {e}")
    })?;
    Ok(StateLock(file))
}

#[cfg(test)]
mod tests {
    #[test]
    fn workstation_journals_have_one_local_writer() {
        let dir =
            std::env::temp_dir().join(format!("anastro-workstation-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let branch = uuid::Uuid::new_v4();
        let first = super::lock_state(&dir, branch).unwrap();
        assert!(super::lock_state(&dir, branch).is_err());
        drop(first);
        assert!(super::lock_state(&dir, branch).is_ok());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
