//! NFSv3 adapter. Listen only on loopback; a mount exports one leased volume.
//! File handles use the engine's lineage, inode and generation fence.
use anastro_dwfs_engine::model::{Kind, ROOT_INO};
use anastro_dwfs_engine::volume::{Attr, RenameFlags, SetAttr};
use anastro_dwfs_engine::{Errno, Error, Volume};
use std::sync::Arc;
use zerofs_nfsserve::nfs::*;
use zerofs_nfsserve::vfs::*;

use crate::mount_policy;

pub struct Nfs {
    pub volume: Arc<Volume>,
    pub uid: u32,
}

fn error(e: Error) -> nfsstat3 {
    match e {
        Error::Fs(e) => match e {
            Errno::NoEnt => nfsstat3::NFS3ERR_NOENT,
            Errno::Exist => nfsstat3::NFS3ERR_EXIST,
            Errno::NotDir => nfsstat3::NFS3ERR_NOTDIR,
            Errno::IsDir => nfsstat3::NFS3ERR_ISDIR,
            Errno::NotEmpty => nfsstat3::NFS3ERR_NOTEMPTY,
            Errno::ReadOnly => nfsstat3::NFS3ERR_ROFS,
            Errno::Perm => nfsstat3::NFS3ERR_PERM,
            Errno::NameTooLong => nfsstat3::NFS3ERR_NAMETOOLONG,
            Errno::CrossDev => nfsstat3::NFS3ERR_XDEV,
            Errno::TooManyLinks => nfsstat3::NFS3ERR_MLINK,
            Errno::NotSup => nfsstat3::NFS3ERR_NOTSUPP,
            Errno::FileTooBig => nfsstat3::NFS3ERR_FBIG,
            Errno::NoSpace => nfsstat3::NFS3ERR_NOSPC,
            _ => nfsstat3::NFS3ERR_INVAL,
        },
        _ => nfsstat3::NFS3ERR_IO,
    }
}
fn attr(a: Attr) -> fattr3 {
    let time = |n: i64| nfstime3 {
        seconds: n.div_euclid(1_000_000_000).clamp(0, u32::MAX as i64) as u32,
        nseconds: n.rem_euclid(1_000_000_000) as u32,
    };
    fattr3 {
        ftype: match a.kind {
            Kind::File => ftype3::NF3REG,
            Kind::Dir => ftype3::NF3DIR,
            Kind::Symlink => ftype3::NF3LNK,
            Kind::Fifo => ftype3::NF3FIFO,
            Kind::Socket => ftype3::NF3SOCK,
        },
        mode: a.perm as u32,
        nlink: a.nlink,
        uid: a.uid,
        gid: a.gid,
        size: a.size,
        used: a.blocks * 512,
        rdev: specdata3::default(),
        fsid: 1,
        fileid: a.ino,
        atime: time(a.mtime),
        mtime: time(a.mtime),
        ctime: time(a.ctime),
    }
}
fn settings(s: sattr3) -> SetAttr {
    SetAttr {
        mode: match s.mode {
            set_mode3::mode(m) => Some((m & 0o777) as u16),
            _ => None,
        },
        uid: match s.uid {
            set_uid3::uid(v) => Some(v),
            _ => None,
        },
        gid: match s.gid {
            set_gid3::gid(v) => Some(v),
            _ => None,
        },
        size: match s.size {
            set_size3::size(v) => Some(v),
            _ => None,
        },
        mtime: match s.mtime {
            set_mtime::SET_TO_CLIENT_TIME(t) => {
                Some(i64::from(t.seconds) * 1_000_000_000 + i64::from(t.nseconds))
            }
            set_mtime::SET_TO_SERVER_TIME => Some(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
                    .min(i64::MAX as u128) as i64,
            ),
            _ => None,
        },
    }
}
impl Nfs {
    async fn io<T: Send + 'static>(
        &self,
        auth: &AuthContext,
        f: impl FnOnce(&Volume) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, nfsstat3> {
        if auth.uid != self.uid && auth.uid != 0 {
            return Err(nfsstat3::NFS3ERR_ACCES);
        }
        let v = self.volume.clone();
        tokio::task::spawn_blocking(move || f(&v))
            .await
            .map_err(|_| nfsstat3::NFS3ERR_SERVERFAULT)?
            .map_err(error)
    }
}
#[async_trait::async_trait]
impl NFSFileSystem for Nfs {
    fn capabilities(&self) -> VFSCapabilities {
        if self.volume.is_read_only() {
            VFSCapabilities::ReadOnly
        } else {
            VFSCapabilities::ReadWrite
        }
    }
    fn root_dir(&self) -> fileid3 {
        ROOT_INO
    }
    async fn lookup(&self, a: &AuthContext, d: u64, n: &filename3) -> Result<u64, nfsstat3> {
        let n = n.as_ref().to_vec();
        self.io(a, move |v| match n.as_slice() {
            b"." => Ok(d),
            b".." => v.parent(d),
            _ => v.lookup(d, &n).map(|a| a.ino),
        })
        .await
    }
    async fn getattr(&self, a: &AuthContext, id: u64) -> Result<fattr3, nfsstat3> {
        self.io(a, move |v| v.getattr(id).map(attr)).await
    }
    async fn setattr(&self, a: &AuthContext, id: u64, s: sattr3) -> Result<fattr3, nfsstat3> {
        self.io(a, move |v| v.setattr(id, settings(s)).map(attr))
            .await
    }
    async fn read(
        &self,
        a: &AuthContext,
        id: u64,
        off: u64,
        count: u32,
    ) -> Result<(Vec<u8>, bool), nfsstat3> {
        self.io(a, move |v| {
            let b = v.read(id, off, count.min(1 << 20))?;
            let eof = off.saturating_add(b.len() as u64) >= v.getattr(id)?.size;
            Ok((b, eof))
        })
        .await
    }
    async fn write(
        &self,
        a: &AuthContext,
        id: u64,
        off: u64,
        data: &[u8],
    ) -> Result<fattr3, nfsstat3> {
        if data.len() > 1 << 20 {
            return Err(nfsstat3::NFS3ERR_INVAL);
        }
        let b = data.to_vec();
        self.io(a, move |v| {
            v.write(id, off, &b)?;
            v.fsync(id)?;
            v.getattr(id).map(attr)
        })
        .await
    }
    async fn create(
        &self,
        a: &AuthContext,
        d: u64,
        n: &filename3,
        s: sattr3,
    ) -> Result<(u64, fattr3), nfsstat3> {
        let n = n.as_ref().to_vec();
        self.io(a, move |v| {
            let s = settings(s);
            let x = v.create(d, &n, Kind::File, s.mode.unwrap_or(0o644))?;
            let x = v.setattr(x.ino, s)?;
            v.sync()?;
            Ok((x.ino, attr(x)))
        })
        .await
    }
    async fn create_exclusive(
        &self,
        a: &AuthContext,
        d: u64,
        n: &filename3,
    ) -> Result<u64, nfsstat3> {
        let n = n.as_ref().to_vec();
        self.io(a, move |v| {
            let x = v.create(d, &n, Kind::File, 0o644)?;
            v.sync()?;
            Ok(x.ino)
        })
        .await
    }
    async fn mkdir(
        &self,
        a: &AuthContext,
        d: u64,
        n: &filename3,
        s: &sattr3,
    ) -> Result<(u64, fattr3), nfsstat3> {
        let n = n.as_ref().to_vec();
        let s = settings(*s);
        self.io(a, move |v| {
            let x = v.create(d, &n, Kind::Dir, s.mode.unwrap_or(0o755))?;
            let x = v.setattr(x.ino, s)?;
            v.sync()?;
            Ok((x.ino, attr(x)))
        })
        .await
    }
    async fn remove(&self, a: &AuthContext, d: u64, n: &filename3) -> Result<(), nfsstat3> {
        let n = n.as_ref().to_vec();
        self.io(a, move |v| {
            if v.lookup(d, &n)?.kind == Kind::Dir {
                v.rmdir(d, &n)?
            } else {
                v.unlink(d, &n)?
            }
            v.sync()
        })
        .await
    }
    async fn rename(
        &self,
        a: &AuthContext,
        d: u64,
        n: &filename3,
        to: u64,
        m: &filename3,
    ) -> Result<(), nfsstat3> {
        let n = n.as_ref().to_vec();
        let m = m.as_ref().to_vec();
        self.io(a, move |v| {
            v.rename(d, &n, to, &m, RenameFlags::default())?;
            v.sync()
        })
        .await
    }
    async fn readdir(
        &self,
        a: &AuthContext,
        d: u64,
        after: u64,
        max: usize,
    ) -> Result<ReadDirResult, nfsstat3> {
        self.io(a, move |v| {
            let names = v.readdir(d, None, usize::MAX)?;
            let start = if after == 0 {
                0
            } else {
                usize::try_from(after).unwrap_or(usize::MAX)
            };
            if start > names.len() {
                return Err(Errno::Inval.into());
            }
            let end = (start + max.min(4096)).min(names.len());
            let mut entries = Vec::new();
            for (i, e) in names[start..end].iter().enumerate() {
                entries.push(DirEntry {
                    fileid: e.ino,
                    name: e.name.clone().into(),
                    attr: attr(v.getattr(e.ino)?),
                    cookie: (start + i + 1) as u64,
                })
            }
            Ok(ReadDirResult {
                entries,
                end: end == names.len(),
            })
        })
        .await
    }
    async fn symlink(
        &self,
        a: &AuthContext,
        d: u64,
        n: &filename3,
        target: &nfspath3,
        _s: &sattr3,
    ) -> Result<(u64, fattr3), nfsstat3> {
        let n = n.as_ref().to_vec();
        let t = target.as_ref().to_vec();
        self.io(a, move |v| {
            let x = v.symlink(d, &n, &t)?;
            v.sync()?;
            Ok((x.ino, attr(x)))
        })
        .await
    }
    async fn readlink(&self, a: &AuthContext, id: u64) -> Result<nfspath3, nfsstat3> {
        self.io(a, move |v| v.readlink(id).map(Into::into)).await
    }
    async fn mknod(
        &self,
        a: &AuthContext,
        d: u64,
        n: &filename3,
        t: ftype3,
        s: &sattr3,
        _spec: Option<&specdata3>,
    ) -> Result<(u64, fattr3), nfsstat3> {
        let k = match t {
            ftype3::NF3FIFO => Kind::Fifo,
            ftype3::NF3SOCK => Kind::Socket,
            _ => return Err(nfsstat3::NFS3ERR_PERM),
        };
        let n = n.as_ref().to_vec();
        let mode = settings(*s).mode.unwrap_or(0o644);
        self.io(a, move |v| {
            let x = v.create(d, &n, k, mode)?;
            v.sync()?;
            Ok((x.ino, attr(x)))
        })
        .await
    }
    async fn link(&self, a: &AuthContext, id: u64, d: u64, n: &filename3) -> Result<(), nfsstat3> {
        let n = n.as_ref().to_vec();
        self.io(a, move |v| {
            v.link(id, d, &n)?;
            v.sync()
        })
        .await
    }
    async fn commit(
        &self,
        a: &AuthContext,
        _id: u64,
        _off: u64,
        _count: u32,
    ) -> Result<writeverf3, nfsstat3> {
        self.io(a, |v| v.sync()).await?;
        Ok(self.get_write_verf())
    }
    fn id_to_fh(&self, id: u64) -> nfs_fh3 {
        nfs_fh3 {
            data: self
                .volume
                .getattr(id)
                .map(|a| self.volume.file_handle(&a).to_vec())
                .unwrap_or_default(),
        }
    }
    fn fh_to_id(&self, h: &nfs_fh3) -> Result<u64, nfsstat3> {
        self.volume
            .from_handle(&h.data)
            .map(|a| a.ino)
            .map_err(|_| nfsstat3::NFS3ERR_STALE)
    }
}

/// An NFS server and its kernel mount. Stop the kernel client before stopping the server.
pub struct NfsMount {
    path: std::path::PathBuf,
    shutdown: tokio_util::sync::CancellationToken,
    server: Option<tokio::task::JoinHandle<std::io::Result<()>>>,
}

impl NfsMount {
    pub async fn unmount(&mut self) -> anyhow::Result<()> {
        let result = tokio::process::Command::new("/sbin/umount")
            .arg(&self.path)
            .status()
            .await?;
        anyhow::ensure!(
            result.success(),
            "unmount {} failed; close files using it and unmount it before exiting",
            self.path.display()
        );
        self.shutdown.cancel();
        if let Some(server) = self.server.take() {
            server.await??;
        }
        Ok(())
    }
}

/// Bind both NFS and MOUNT to one ephemeral loopback TCP port, then mount it.
pub async fn mount(
    volume: Arc<Volume>,
    path: &std::path::Path,
    uid: u32,
) -> anyhow::Result<NfsMount> {
    use zerofs_nfsserve::tcp::{NFSTcp, NFSTcpListener};
    let path = std::fs::canonicalize(path)?;
    anyhow::ensure!(
        !path.starts_with("/Volumes"),
        "DWFS mountpoints must be outside /Volumes"
    );
    anyhow::ensure!(
        std::fs::read_dir(&path)?.next().is_none(),
        "mountpoint must be empty"
    );
    let server = NFSTcpListener::bind("127.0.0.1:0".parse()?, Nfs { volume, uid })
        .await?
        .with_privileged_clients();
    let port = server.get_listen_port();
    let shutdown = tokio_util::sync::CancellationToken::new();
    let stop = shutdown.clone();
    let server = tokio::spawn(async move { server.handle_with_shutdown(stop).await });
    #[cfg(target_os = "macos")]
    let mut command = tokio::process::Command::new("/sbin/mount_nfs");
    #[cfg(not(target_os = "macos"))]
    let mut command = {
        let mut c = tokio::process::Command::new("mount");
        c.args(["-t", "nfs"]);
        c
    };
    let options = nfs_mount_options(port);
    let result = command
        .arg("-o")
        .arg(options)
        .arg("127.0.0.1:/")
        .arg(&path)
        .status()
        .await;
    if !result.as_ref().is_ok_and(|s| s.success()) {
        shutdown.cancel();
        let _ = server.await;
        anyhow::bail!("mounting NFS at {} failed: {:?}", path.display(), result);
    }
    #[cfg(target_os = "macos")]
    {
        let _ = tokio::process::Command::new("/usr/bin/mdutil")
            .args(["-i", "off"])
            .arg(&path)
            .output()
            .await;
    }
    let mut mount = NfsMount {
        path,
        shutdown,
        server: Some(server),
    };
    if let Err(error) = mount_policy::verify(&mount.path) {
        let detach = mount.unmount().await;
        return match detach {
            Ok(()) => Err(error.context("workspace mount policy attestation failed")),
            Err(detach) => Err(error.context(format!(
                "workspace mount policy attestation failed; detaching it also failed: {detach:#}"
            ))),
        };
    }
    Ok(mount)
}

fn nfs_mount_options(port: u16) -> String {
    #[cfg(target_os = "macos")]
    let platform = "locallocks,rdirplus,nobrowse";
    #[cfg(not(target_os = "macos"))]
    let platform = "nolock";
    format!(
        "vers=3,tcp,resvport,port={port},mountport={port},{platform},{},actimeo=60",
        mount_policy::options()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use anastro_dwfs_engine::crypto::{Key32, VolumeKeys};
    use anastro_dwfs_engine::{Mode, Owner, VolumeOptions};
    use uuid::Uuid;
    fn volume(dir: &std::path::Path) -> Arc<Volume> {
        Arc::new(
            Volume::mount(VolumeOptions {
                state_dir: dir.into(),
                org: Uuid::now_v7(),
                lineage: Uuid::now_v7(),
                mode: Mode::ReadWrite {
                    branch: Uuid::now_v7(),
                    epoch: 1,
                },
                base: None,
                keys: VolumeKeys::new(&Key32::generate(), Some(&Key32::generate())),
                remote: None,
                locations: None,
                pack_size: Default::default(),
                cache: Default::default(),
                owner: Owner { uid: 501, gid: 20 },
                compact_journal_at: 64 << 20,
            })
            .unwrap(),
        )
    }
    fn auth() -> AuthContext {
        AuthContext {
            uid: 501,
            gid: 20,
            gids: vec![],
        }
    }
    #[test]
    fn mount_request_contains_the_workspace_policy() {
        let options = nfs_mount_options(123);
        for required in anastro_agent_proto::WORKSPACE_MOUNT_POLICY {
            assert!(options.split(',').any(|option| option == required));
        }
    }
    #[tokio::test]
    async fn rejects_unprivileged_loopback_clients() {
        use tokio::io::AsyncReadExt;
        use zerofs_nfsserve::tcp::{NFSTcp, NFSTcpListener};
        let dir = tempfile::tempdir().unwrap();
        let listener = NFSTcpListener::bind(
            "127.0.0.1:0".parse().unwrap(),
            Nfs {
                volume: volume(dir.path()),
                uid: 501,
            },
        )
        .await
        .unwrap()
        .with_privileged_clients();
        let port = listener.get_listen_port();
        let cancel = tokio_util::sync::CancellationToken::new();
        let stop = cancel.clone();
        let task = tokio::spawn(async move { listener.handle_with_shutdown(stop).await });
        let mut client = tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))
            .await
            .unwrap();
        assert!(client.local_addr().unwrap().port() >= 1024);
        let mut b = [0u8; 1];
        assert_eq!(
            tokio::time::timeout(std::time::Duration::from_secs(2), client.read(&mut b))
                .await
                .unwrap()
                .unwrap(),
            0
        );
        cancel.cancel();
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn operations_permissions_handles_and_readonly_fence() {
        let dir = tempfile::tempdir().unwrap();
        let vol = volume(dir.path());
        let n = Nfs {
            volume: vol.clone(),
            uid: 501,
        };
        let id = n
            .create_exclusive(&auth(), ROOT_INO, &b"test".as_slice().into())
            .await
            .unwrap();
        n.write(&auth(), id, 0, b"contents").await.unwrap();
        assert_eq!(
            n.read(&auth(), id, 0, 100).await.unwrap(),
            (b"contents".to_vec(), true)
        );
        let handle = n.id_to_fh(id);
        assert_eq!(n.fh_to_id(&handle).unwrap(), id);
        let other_dir = tempfile::tempdir().unwrap();
        let other = Nfs {
            volume: volume(other_dir.path()),
            uid: 501,
        };
        assert!(matches!(
            other.fh_to_id(&handle),
            Err(nfsstat3::NFS3ERR_STALE)
        ));
        let wrong = AuthContext {
            uid: 502,
            gid: 20,
            gids: vec![],
        };
        assert!(matches!(
            n.read(&wrong, id, 0, 100).await,
            Err(nfsstat3::NFS3ERR_ACCES)
        ));
        vol.set_paused(true).unwrap();
        assert!(matches!(
            n.write(&auth(), id, 0, b"bad").await,
            Err(nfsstat3::NFS3ERR_ROFS)
        ));
        vol.set_paused(false).unwrap();
        n.remove(&auth(), ROOT_INO, &b"test".as_slice().into())
            .await
            .unwrap();
        assert!(matches!(n.fh_to_id(&handle), Err(nfsstat3::NFS3ERR_STALE)));
    }
}
