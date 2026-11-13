//! A workstation uses its own enrolled device for both authorization and DWFS leases.
use crate::remote::Session;
use anastro_agent_proto::dwfs_key::{UnwrapRequest, UnwrapResponse};
use anastro_api_types::dwfs::*;
use anastro_dwfsd::control::*;
use anastro_iroh_transport::{DWFS_ALPN, Method};
use std::{
    path::Path,
    sync::{Arc, RwLock},
};

struct Workstation(Session);
impl Workstation {
    async fn call<T: serde::de::DeserializeOwned>(
        &self,
        m: Method,
        p: &str,
        body: Option<serde_json::Value>,
    ) -> anyhow::Result<T> {
        self.0.call_on(DWFS_ALPN, None, m, p, body.as_ref()).await
    }
}
#[async_trait::async_trait]
impl ControlPlane for Workstation {
    async fn acquire(&self, _: uuid::Uuid) -> anyhow::Result<anastro_dwfsd::control::Lease> {
        anyhow::bail!("workstation mounts are read-only")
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
        self.call(Method::POST, &format!("/v1/leases/{l}/renew"), None)
            .await
    }
    async fn release(&self, l: uuid::Uuid) -> anyhow::Result<()> {
        self.call(Method::DELETE, &format!("/v1/leases/{l}"), None)
            .await
    }
    async fn presign(&self, _: uuid::Uuid, _: &PresignPuts) -> anyhow::Result<Vec<Put>> {
        anyhow::bail!("read-only mount")
    }
    async fn commit(&self, _: uuid::Uuid, _: &CommitSnapshot) -> anyhow::Result<CommitResult> {
        anyhow::bail!("read-only mount")
    }
    async fn register(&self, _: &RegisterLocations) -> anyhow::Result<()> {
        anyhow::bail!("read-only mount")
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
    async fn mark_portable(&self, _: &str, _: uuid::Uuid) -> anyhow::Result<()> {
        anyhow::bail!("read-only mount")
    }
    async fn unwrap(&self, r: &UnwrapRequest) -> anyhow::Result<UnwrapResponse> {
        self.0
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
    let cp: Arc<dyn ControlPlane> = Arc::new(Workstation(session.clone()));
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
        let owner=Owner{uid:rustix::process::getuid().as_raw(),gid:rustix::process::getgid().as_raw()};
        let vol=Arc::new(tokio::task::spawn_blocking(move || Volume::mount(VolumeOptions{state_dir:state,org:lease.org,lineage:lease.lineage,mode:Mode::ReadOnly,base:Some(base),keys:VolumeKeys::new(&lmk,None),remote:Some(remote),locations:Some(locations),pack_size:Default::default(),cache:CacheLimits::default(),owner,compact_journal_at:DEFAULT_COMPACT_AT})).await??);
        #[cfg(target_os="macos")]
        let frontend=anastro_dwfs_frontends::nfs::mount(vol.clone(), &path, owner.uid).await?;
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
                    let next=async { authorize().await?; cp.renew(lease_id).await }.await;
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
