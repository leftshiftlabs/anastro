//! NFSv3 adapter. Listen only on loopback; a mount exports one leased volume.
//! File handles use the engine's lineage, inode and generation fence.
use anastro_dwfs_engine::model::{Kind, NAME_MAX, ROOT_INO};
use anastro_dwfs_engine::volume::{Attr, RenameFlags, SetAttr};
use anastro_dwfs_engine::{Errno, Error, Volume};
use std::collections::{HashMap, VecDeque, hash_map::RandomState};
use std::hash::{BuildHasher, Hash};
use std::sync::{Arc, Mutex};
use zerofs_nfsserve::nfs::*;
use zerofs_nfsserve::vfs::*;

use crate::mount_policy;

pub struct Nfs {
    pub volume: Arc<Volume>,
    pub uid: u32,
    cookies: Arc<Mutex<CookieCache>>,
}

const COOKIE_CACHE_ENTRIES: usize = READDIR_MAX_ENTRIES * 2;
const COOKIE_CACHE_NAME_BYTES: usize = READDIR_MAX_RESPONSE_BYTES * 2;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct DirCursor {
    dir: u64,
    name: Vec<u8>,
}

struct CookieCache {
    cursors: HashMap<u64, DirCursor>,
    insertion_order: VecDeque<u64>,
    name_bytes: usize,
    hash: RandomState,
}

impl Default for CookieCache {
    fn default() -> Self {
        Self {
            cursors: HashMap::new(),
            insertion_order: VecDeque::new(),
            name_bytes: 0,
            hash: RandomState::new(),
        }
    }
}

impl CookieCache {
    fn resolve(&self, dir: u64, cookie: u64) -> Option<Vec<u8>> {
        let cursor = self.cursors.get(&cookie)?;
        (cursor.dir == dir).then(|| cursor.name.clone())
    }

    fn cookie_for(&mut self, dir: u64, name: &[u8]) -> u64 {
        let cursor = DirCursor {
            dir,
            name: name.to_vec(),
        };
        let mut cookie = self.hash.hash_one(&cursor).max(1);
        loop {
            match self.cursors.get(&cookie) {
                Some(existing) if existing == &cursor => return cookie,
                Some(_) => cookie = cookie.wrapping_add(1).max(1),
                None => break,
            }
        }
        self.name_bytes = self.name_bytes.saturating_add(cursor.name.len());
        self.cursors.insert(cookie, cursor);
        self.insertion_order.push_back(cookie);
        while self.cursors.len() > COOKIE_CACHE_ENTRIES || self.name_bytes > COOKIE_CACHE_NAME_BYTES
        {
            let Some(oldest) = self.insertion_order.pop_front() else {
                break;
            };
            if let Some(removed) = self.cursors.remove(&oldest) {
                self.name_bytes = self.name_bytes.saturating_sub(removed.name.len());
            }
        }
        cookie
    }
}

struct EnginePage {
    entries: Vec<anastro_dwfs_engine::volume::DirEntry>,
    end: bool,
    first_name_too_large: bool,
}

fn bounded_engine_readdir(
    after: Option<&[u8]>,
    budget: ReadDirBudget,
    read: impl FnOnce(Option<&[u8]>, usize) -> Result<Vec<anastro_dwfs_engine::volume::DirEntry>, Error>,
) -> Result<EnginePage, Error> {
    let limit = budget.max_entries.min(READDIR_MAX_ENTRIES);
    if limit == 0 || budget.max_name_bytes == 0 {
        return Ok(EnginePage {
            entries: Vec::new(),
            end: false,
            first_name_too_large: true,
        });
    }
    let mut entries = read(after, limit)?;
    let engine_reached_end = entries.len() < limit;
    let mut name_bytes = 0usize;
    let mut keep = 0usize;
    for entry in &entries {
        let Some(next) = name_bytes.checked_add(entry.name.len()) else {
            break;
        };
        if next > budget.max_name_bytes {
            break;
        }
        name_bytes = next;
        keep += 1;
    }
    let first_name_too_large = keep == 0 && !entries.is_empty();
    let names_exhausted_budget = keep < entries.len();
    entries.truncate(keep);
    Ok(EnginePage {
        entries,
        end: engine_reached_end && !names_exhausted_budget,
        first_name_too_large,
    })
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
    pub fn new(volume: Arc<Volume>, uid: u32) -> Self {
        Self {
            volume,
            uid,
            cookies: Arc::new(Mutex::new(CookieCache::default())),
        }
    }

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

    async fn io_nfs<T: Send + 'static>(
        &self,
        auth: &AuthContext,
        f: impl FnOnce(&Volume) -> Result<T, nfsstat3> + Send + 'static,
    ) -> Result<T, nfsstat3> {
        if auth.uid != self.uid && auth.uid != 0 {
            return Err(nfsstat3::NFS3ERR_ACCES);
        }
        let volume = self.volume.clone();
        tokio::task::spawn_blocking(move || f(&volume))
            .await
            .map_err(|_| nfsstat3::NFS3ERR_SERVERFAULT)?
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
        budget: ReadDirBudget,
    ) -> Result<ReadDirResult, nfsstat3> {
        let after = if after == 0 {
            None
        } else {
            Some(
                self.cookies
                    .lock()
                    .map_err(|_| nfsstat3::NFS3ERR_SERVERFAULT)?
                    .resolve(d, after)
                    .ok_or(nfsstat3::NFS3ERR_BAD_COOKIE)?,
            )
        };
        let cookies = self.cookies.clone();
        self.io_nfs(a, move |v| {
            let page = bounded_engine_readdir(after.as_deref(), budget, |cursor, limit| {
                v.readdir(d, cursor, limit)
            })
            .map_err(error)?;
            if page.first_name_too_large {
                return Err(nfsstat3::NFS3ERR_TOOSMALL);
            }
            let mut entries = Vec::new();
            entries
                .try_reserve(page.entries.len())
                .map_err(|_| nfsstat3::NFS3ERR_SERVERFAULT)?;
            let mut cache = cookies.lock().map_err(|_| nfsstat3::NFS3ERR_SERVERFAULT)?;
            for e in page.entries {
                if e.name.is_empty() {
                    return Err(nfsstat3::NFS3ERR_INVAL);
                }
                if e.name.len() > NAME_MAX {
                    return Err(nfsstat3::NFS3ERR_NAMETOOLONG);
                }
                entries.push(DirEntry {
                    fileid: e.ino,
                    cookie: cache.cookie_for(d, &e.name),
                    name: e.name.into(),
                    attr: attr(v.getattr(e.ino).map_err(error)?),
                })
            }
            Ok(ReadDirResult {
                entries,
                end: page.end,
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
    let server = NFSTcpListener::bind("127.0.0.1:0".parse()?, Nfs::new(volume, uid))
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
    use std::cell::Cell;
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

    fn budget(max_entries: usize, max_name_bytes: usize) -> ReadDirBudget {
        ReadDirBudget {
            max_entries,
            max_name_bytes,
        }
    }

    async fn collect_names(nfs: &Nfs, page_entries: usize) -> Vec<Vec<u8>> {
        let mut cookie = 0;
        let mut names = Vec::new();
        loop {
            let page = nfs
                .readdir(
                    &auth(),
                    ROOT_INO,
                    cookie,
                    budget(page_entries, READDIR_MAX_RESPONSE_BYTES),
                )
                .await
                .unwrap();
            if let Some(last) = page.entries.last() {
                cookie = last.cookie;
            }
            names.extend(page.entries.into_iter().map(|entry| entry.name.0));
            if page.end {
                break;
            }
        }
        names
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
            Nfs::new(volume(dir.path()), 501),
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
        let n = Nfs::new(vol.clone(), 501);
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
        let other = Nfs::new(volume(other_dir.path()), 501);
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

    #[test]
    fn engine_enumeration_limit_is_never_unbounded() {
        let observed = Cell::new(0usize);
        let page = bounded_engine_readdir(None, budget(usize::MAX, usize::MAX), |_, limit| {
            observed.set(limit);
            Ok(Vec::new())
        })
        .unwrap();
        assert_eq!(observed.get(), READDIR_MAX_ENTRIES);
        assert!(page.entries.is_empty());
        assert!(page.end);
    }

    #[tokio::test]
    async fn paginates_a_directory_larger_than_the_server_page_limit() {
        let dir = tempfile::tempdir().unwrap();
        let volume = volume(dir.path());
        for index in 0..=READDIR_MAX_ENTRIES {
            let name = format!("entry-{index:05}");
            volume
                .create(ROOT_INO, name.as_bytes(), Kind::File, 0o644)
                .unwrap();
        }
        let nfs = Nfs::new(volume, 501);
        let names = collect_names(&nfs, usize::MAX).await;
        assert_eq!(names.len(), READDIR_MAX_ENTRIES + 1);
        assert_eq!(names.first().unwrap(), b"entry-00000");
        assert_eq!(names.last().unwrap(), b"entry-04096");
    }

    #[tokio::test]
    async fn tiny_pages_retry_with_stable_cookies() {
        let dir = tempfile::tempdir().unwrap();
        let volume = volume(dir.path());
        for name in [b"a", b"b", b"c", b"d"] {
            volume.create(ROOT_INO, name, Kind::File, 0o644).unwrap();
        }
        let nfs = Nfs::new(volume, 501);
        let first = nfs
            .readdir(&auth(), ROOT_INO, 0, budget(1, 1))
            .await
            .unwrap();
        let retry = nfs
            .readdir(&auth(), ROOT_INO, 0, budget(1, 1))
            .await
            .unwrap();
        assert_eq!(
            first.entries[0].name.as_ref(),
            retry.entries[0].name.as_ref()
        );
        assert_eq!(first.entries[0].cookie, retry.entries[0].cookie);
        assert_eq!(
            collect_names(&nfs, 1).await,
            [b"a".to_vec(), b"b".to_vec(), b"c".to_vec(), b"d".to_vec()]
        );
    }

    #[tokio::test]
    async fn name_byte_budget_precedes_metadata_expansion() {
        let dir = tempfile::tempdir().unwrap();
        let volume = volume(dir.path());
        for name in [b"aa".as_slice(), b"bbb", b"cccc"] {
            volume.create(ROOT_INO, name, Kind::File, 0o644).unwrap();
        }
        let nfs = Nfs::new(volume, 501);
        let page = nfs
            .readdir(&auth(), ROOT_INO, 0, budget(100, 5))
            .await
            .unwrap();
        assert_eq!(page.entries.len(), 2);
        assert!(!page.end);
        assert!(matches!(
            nfs.readdir(&auth(), ROOT_INO, 0, budget(100, 1)).await,
            Err(nfsstat3::NFS3ERR_TOOSMALL)
        ));
    }

    #[tokio::test]
    async fn cursor_survives_mutation_without_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let volume = volume(dir.path());
        for name in [b"a", b"c", b"e"] {
            volume.create(ROOT_INO, name, Kind::File, 0o644).unwrap();
        }
        let nfs = Nfs::new(volume.clone(), 501);
        let first = nfs
            .readdir(&auth(), ROOT_INO, 0, budget(2, 100))
            .await
            .unwrap();
        assert_eq!(
            first
                .entries
                .iter()
                .map(|entry| entry.name.as_ref())
                .collect::<Vec<_>>(),
            [b"a".as_slice(), b"c"]
        );
        let cookie = first.entries.last().unwrap().cookie;
        volume.create(ROOT_INO, b"b", Kind::File, 0o644).unwrap();
        volume.create(ROOT_INO, b"d", Kind::File, 0o644).unwrap();
        volume.unlink(ROOT_INO, b"c").unwrap();
        let second = nfs
            .readdir(&auth(), ROOT_INO, cookie, budget(10, 100))
            .await
            .unwrap();
        assert_eq!(
            second
                .entries
                .iter()
                .map(|entry| entry.name.as_ref())
                .collect::<Vec<_>>(),
            [b"d".as_slice(), b"e"]
        );
        assert!(second.end);
    }

    #[tokio::test]
    async fn rejects_invalid_and_near_overflow_cookies() {
        let dir = tempfile::tempdir().unwrap();
        let nfs = Nfs::new(volume(dir.path()), 501);
        for cookie in [1, u64::MAX - 1, u64::MAX] {
            assert!(matches!(
                nfs.readdir(&auth(), ROOT_INO, cookie, budget(1, 100)).await,
                Err(nfsstat3::NFS3ERR_BAD_COOKIE)
            ));
        }
    }
}
