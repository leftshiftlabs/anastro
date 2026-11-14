//! The Linux frontend (§13.15): the engine's inode-numbered API as a FUSE
//! filesystem, through `fuser` (the kernel protocol directly; no libfuse).
//!
//! The engine is the only writer behind one kernel, so entries and
//! attributes are cached for long ([`TTL`]) and file contents survive
//! reopens; a rollback remounts rather than invalidating. The kernel's
//! writeback cache holds writes until it flushes them, which `syncfs()` on
//! the mount forces: that is the checkpoint barrier (§13.7). Locks stay in
//! the kernel (no `FUSE_POSIX_LOCKS`), xattrs are the `user.` namespace
//! only, and `.`/`..` come from [`Volume::parent`].

use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anastro_agent_proto::WORKSPACE_MOUNT_POLICY;
use anastro_dwfs_engine::model::{BLOCK_SIZE, Ino, Kind};
use anastro_dwfs_engine::{Attr, Error, RenameFlags, SetAttr, Volume, XattrSet, names};
use fuser::{
    AccessFlags, BackgroundSession, Config, Errno, FileAttr, FileHandle, FileType, Filesystem,
    FopenFlags, Generation, INodeNo, InitFlags, KernelConfig, LockOwner, MountOption, OpenFlags,
    ReplyAttr, ReplyCreate, ReplyData, ReplyDirectory, ReplyEmpty, ReplyEntry, ReplyOpen,
    ReplyStatfs, ReplyWrite, ReplyXattr, Request, SessionACL, TimeOrNow, WriteFlags,
};
use parking_lot::Mutex;

use crate::mount_policy;

/// Entry and attribute timeout: one writer, and rollbacks remount.
pub const TTL: Duration = Duration::from_secs(3600);
/// Entries fetched per `readdir` page from the engine.
const DIR_PAGE: usize = 512;

#[derive(Debug, Clone)]
pub struct MountOptions {
    /// Shown as the mount's source (`/proc/mounts`), e.g. `dwfs:<machine>`.
    pub fs_name: String,
    /// Request-serving threads.
    pub threads: usize,
    /// Let other users in (`allow_other`): `virtiofsd` and the guest's root.
    pub allow_other: bool,
}

impl Default for MountOptions {
    fn default() -> Self {
        Self {
            fs_name: "dwfs".into(),
            threads: 8,
            allow_other: true,
        }
    }
}

/// A live FUSE mount. Dropping it unmounts.
pub struct FuseMount {
    path: PathBuf,
    session: Option<BackgroundSession>,
}

impl FuseMount {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Unmount and wait for the request threads to end.
    pub fn unmount(mut self) -> std::io::Result<()> {
        match self.session.take() {
            Some(s) => s.umount_and_join(),
            None => Ok(()),
        }
    }
}

impl Drop for FuseMount {
    fn drop(&mut self) {
        if let Some(s) = self.session.take()
            && let Err(e) = s.umount_and_join()
        {
            tracing::warn!(path = %self.path.display(), error = %e, "unmounting");
        }
    }
}

/// Mount `vol` at `path` (an existing directory) and serve it in the
/// background.
pub fn mount(vol: Arc<Volume>, path: &Path, opts: &MountOptions) -> std::io::Result<FuseMount> {
    let mut config = Config::default();
    config.mount_options = vec![
        MountOption::FSName(opts.fs_name.clone()),
        MountOption::Subtype("dwfs".into()),
        MountOption::DefaultPermissions,
    ];
    config.mount_options.extend(security_mount_options());
    config.mount_options.push(MountOption::NoAtime);
    config.mount_options.push(if vol.is_read_only() {
        MountOption::RO
    } else {
        MountOption::RW
    });
    if opts.allow_other {
        config.acl = SessionACL::All;
    }
    config.n_threads = Some(opts.threads.max(1));
    config.clone_fd = true;
    let session = fuser::spawn_mount(Fuse::new(vol), path, &config)?;
    if let Err(error) = mount_policy::verify(path) {
        let _ = session.umount_and_join();
        return Err(std::io::Error::other(format!(
            "workspace mount policy attestation failed: {error:#}"
        )));
    }
    Ok(FuseMount {
        path: path.to_owned(),
        session: Some(session),
    })
}

fn security_mount_options() -> Vec<MountOption> {
    WORKSPACE_MOUNT_POLICY
        .into_iter()
        .map(|option| match option {
            "nodev" => MountOption::NoDev,
            "nosuid" => MountOption::NoSuid,
            "noexec" => MountOption::NoExec,
            _ => unreachable!("unknown workspace mount policy option"),
        })
        .collect()
}

/// The `fuser` filesystem over a volume.
pub struct Fuse {
    vol: Arc<Volume>,
    dirs: Mutex<HashMap<u64, Listing>>,
    next_fh: AtomicU64,
    /// Inodes whose last link went while the kernel still caches them,
    /// until it forgets them. With the writeback cache the kernel owns
    /// their times and flushes them (`SETATTR`) at the next `syncfs()`;
    /// answering `ENOENT` would fail the checkpoint barrier.
    gone: Mutex<HashMap<Ino, Attr>>,
}

/// An open directory: entries in name order, fetched page by page. Offsets
/// are positions in it (0 and 1 are `.` and `..`), so they stay valid
/// while the directory changes.
#[derive(Default)]
struct Listing {
    entries: Vec<(Vec<u8>, Ino, Kind)>,
    done: bool,
}

impl Fuse {
    pub fn new(vol: Arc<Volume>) -> Self {
        Self {
            vol,
            dirs: Mutex::default(),
            next_fh: AtomicU64::new(1),
            gone: Mutex::default(),
        }
    }
}

fn errno(e: &Error) -> Errno {
    if !matches!(e, Error::Fs(_)) {
        tracing::warn!(error = %e, "dwfs");
    }
    Errno::from_i32(e.errno())
}

fn kind(k: Kind) -> FileType {
    match k {
        Kind::File => FileType::RegularFile,
        Kind::Dir => FileType::Directory,
        Kind::Symlink => FileType::Symlink,
        Kind::Fifo => FileType::NamedPipe,
        Kind::Socket => FileType::Socket,
    }
}

fn time(ns: i64) -> SystemTime {
    if ns >= 0 {
        UNIX_EPOCH + Duration::from_nanos(ns as u64)
    } else {
        UNIX_EPOCH - Duration::from_nanos(ns.unsigned_abs())
    }
}

fn ns(t: SystemTime) -> i64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i64,
        Err(e) => -(e.duration().as_nanos() as i64),
    }
}

fn file_attr(a: &Attr) -> FileAttr {
    FileAttr {
        ino: INodeNo(a.ino),
        size: a.size,
        blocks: a.blocks,
        atime: time(a.atime()),
        mtime: time(a.mtime),
        ctime: time(a.ctime),
        crtime: time(a.btime),
        kind: kind(a.kind),
        perm: a.perm,
        nlink: a.nlink,
        uid: a.uid,
        gid: a.gid,
        rdev: 0,
        blksize: BLOCK_SIZE as u32,
        flags: 0,
    }
}

impl Fuse {
    fn entry(&self, r: anastro_dwfs_engine::Result<Attr>, reply: ReplyEntry) {
        match r {
            Ok(a) => reply.entry(&TTL, &file_attr(&a), Generation(a.generation)),
            Err(e) => reply.error(errno(&e)),
        }
    }

    fn empty(&self, r: anastro_dwfs_engine::Result<()>, reply: ReplyEmpty) {
        match r {
            Ok(()) => reply.ok(),
            Err(e) => reply.error(errno(&e)),
        }
    }

    fn create_node(
        &self,
        parent: INodeNo,
        name: &OsStr,
        k: Kind,
        mode: u32,
        umask: u32,
    ) -> anastro_dwfs_engine::Result<Attr> {
        let perm = (mode & !umask & 0o777) as u16;
        self.vol.create(parent.0, name.as_bytes(), k, perm)
    }

    /// Remember `name`'s inode if removing it takes its last link.
    fn removing(&self, parent: INodeNo, name: &OsStr) -> Option<Attr> {
        self.vol
            .lookup(parent.0, name.as_bytes())
            .ok()
            .filter(|a| a.kind == Kind::Dir || a.nlink <= 1)
    }

    fn removed(&self, a: Option<Attr>) {
        if let Some(mut a) = a {
            a.nlink = 0;
            self.gone.lock().insert(a.ino, a);
        }
    }

    fn xattr_reply(data: Vec<u8>, size: u32, reply: ReplyXattr) {
        if size == 0 {
            reply.size(data.len() as u32);
        } else if (size as usize) < data.len() {
            reply.error(Errno::ERANGE);
        } else {
            reply.data(&data);
        }
    }
}

impl Filesystem for Fuse {
    fn init(&mut self, _req: &Request, config: &mut KernelConfig) -> std::io::Result<()> {
        // Each where the kernel has it: the writeback cache (§13.15), lookups
        // in one directory in parallel, symlink caching, and `lookup(".")`
        // for file handles of `{ino, generation}` (`name_to_handle_at`).
        for flag in [
            InitFlags::FUSE_WRITEBACK_CACHE,
            InitFlags::FUSE_PARALLEL_DIROPS,
            InitFlags::FUSE_CACHE_SYMLINKS,
            InitFlags::FUSE_EXPORT_SUPPORT,
        ] {
            if flag == InitFlags::FUSE_WRITEBACK_CACHE && self.vol.is_read_only() {
                continue;
            }
            let _ = config.add_capabilities(flag);
        }
        Ok(())
    }

    fn lookup(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEntry) {
        let r = match name.as_bytes() {
            b"." => self.vol.getattr(parent.0),
            b".." => self.vol.parent(parent.0).and_then(|p| self.vol.getattr(p)),
            n => self.vol.lookup(parent.0, n),
        };
        self.entry(r, reply);
    }

    fn forget(&self, _req: &Request, ino: INodeNo, _nlookup: u64) {
        self.gone.lock().remove(&ino.0);
    }

    fn getattr(&self, _req: &Request, ino: INodeNo, _fh: Option<FileHandle>, reply: ReplyAttr) {
        match self.vol.getattr(ino.0) {
            Ok(a) => reply.attr(&TTL, &file_attr(&a)),
            Err(e) => match self.gone.lock().get(&ino.0) {
                Some(a) => reply.attr(&TTL, &file_attr(a)),
                None => reply.error(errno(&e)),
            },
        }
    }

    fn setattr(
        &self,
        _req: &Request,
        ino: INodeNo,
        mode: Option<u32>,
        uid: Option<u32>,
        gid: Option<u32>,
        size: Option<u64>,
        _atime: Option<TimeOrNow>,
        mtime: Option<TimeOrNow>,
        _ctime: Option<SystemTime>,
        _fh: Option<FileHandle>,
        _crtime: Option<SystemTime>,
        _chgtime: Option<SystemTime>,
        _bkuptime: Option<SystemTime>,
        _flags: Option<fuser::BsdFileFlags>,
        reply: ReplyAttr,
    ) {
        let s = SetAttr {
            mode: mode.map(|m| (m & 0o7777) as u16),
            uid,
            gid,
            size,
            mtime: mtime.map(|t| match t {
                TimeOrNow::SpecificTime(t) => ns(t),
                TimeOrNow::Now => ns(SystemTime::now()),
            }),
        };
        let times_only = s.mode.is_none() && s.uid.is_none() && s.gid.is_none() && s.size.is_none();
        let mtime = s.mtime;
        match self.vol.setattr(ino.0, s) {
            Ok(a) => reply.attr(&TTL, &file_attr(&a)),
            Err(e) => match self.gone.lock().get_mut(&ino.0).filter(|_| times_only) {
                Some(a) => {
                    a.mtime = mtime.unwrap_or(a.mtime);
                    reply.attr(&TTL, &file_attr(a));
                }
                None => reply.error(errno(&e)),
            },
        }
    }

    fn readlink(&self, _req: &Request, ino: INodeNo, reply: ReplyData) {
        match self.vol.readlink(ino.0) {
            Ok(t) => reply.data(&t),
            Err(e) => reply.error(errno(&e)),
        }
    }

    fn mknod(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        mode: u32,
        umask: u32,
        _rdev: u32,
        reply: ReplyEntry,
    ) {
        // §13.4: no device nodes.
        let k = match mode & libc::S_IFMT {
            libc::S_IFREG => Kind::File,
            libc::S_IFIFO => Kind::Fifo,
            libc::S_IFSOCK => Kind::Socket,
            _ => return reply.error(Errno::EPERM),
        };
        self.entry(self.create_node(parent, name, k, mode, umask), reply);
    }

    fn mkdir(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        mode: u32,
        umask: u32,
        reply: ReplyEntry,
    ) {
        self.entry(
            self.create_node(parent, name, Kind::Dir, mode, umask),
            reply,
        );
    }

    fn unlink(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        let a = self.removing(parent, name);
        let r = self.vol.unlink(parent.0, name.as_bytes());
        if r.is_ok() {
            self.removed(a);
        }
        self.empty(r, reply);
    }

    fn rmdir(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        let a = self.removing(parent, name);
        let r = self.vol.rmdir(parent.0, name.as_bytes());
        if r.is_ok() {
            self.removed(a);
        }
        self.empty(r, reply);
    }

    fn symlink(
        &self,
        _req: &Request,
        parent: INodeNo,
        link_name: &OsStr,
        target: &Path,
        reply: ReplyEntry,
    ) {
        self.entry(
            self.vol.symlink(
                parent.0,
                link_name.as_bytes(),
                target.as_os_str().as_bytes(),
            ),
            reply,
        );
    }

    fn rename(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        newparent: INodeNo,
        newname: &OsStr,
        flags: fuser::RenameFlags,
        reply: ReplyEmpty,
    ) {
        let supported =
            (fuser::RenameFlags::RENAME_NOREPLACE | fuser::RenameFlags::RENAME_EXCHANGE).bits();
        let noreplace = flags.contains(fuser::RenameFlags::RENAME_NOREPLACE);
        let exchange = flags.contains(fuser::RenameFlags::RENAME_EXCHANGE);
        if flags.bits() & !supported != 0 || (noreplace && exchange) {
            reply.error(Errno::EINVAL);
            return;
        }
        let flags = RenameFlags {
            noreplace,
            exchange,
        };
        let replaced = (!exchange)
            .then(|| self.removing(newparent, newname))
            .flatten();
        let r = self.vol.rename(
            parent.0,
            name.as_bytes(),
            newparent.0,
            newname.as_bytes(),
            flags,
        );
        if r.is_ok() {
            self.removed(replaced);
        }
        self.empty(r, reply);
    }

    fn link(
        &self,
        _req: &Request,
        ino: INodeNo,
        newparent: INodeNo,
        newname: &OsStr,
        reply: ReplyEntry,
    ) {
        self.entry(self.vol.link(ino.0, newparent.0, newname.as_bytes()), reply);
    }

    fn open(&self, _req: &Request, ino: INodeNo, _flags: OpenFlags, reply: ReplyOpen) {
        match self.vol.open(ino.0) {
            Ok(()) => reply.opened(FileHandle(0), FopenFlags::FOPEN_KEEP_CACHE),
            Err(e) => reply.error(errno(&e)),
        }
    }

    fn read(
        &self,
        _req: &Request,
        ino: INodeNo,
        _fh: FileHandle,
        offset: u64,
        size: u32,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        reply: ReplyData,
    ) {
        match self.vol.read(ino.0, offset, size) {
            Ok(d) => reply.data(&d),
            Err(e) => reply.error(errno(&e)),
        }
    }

    fn write(
        &self,
        _req: &Request,
        ino: INodeNo,
        _fh: FileHandle,
        offset: u64,
        data: &[u8],
        _write_flags: WriteFlags,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        reply: ReplyWrite,
    ) {
        match self.vol.write(ino.0, offset, data) {
            Ok(n) => reply.written(n),
            Err(e) => reply.error(errno(&e)),
        }
    }

    fn flush(
        &self,
        _req: &Request,
        _ino: INodeNo,
        _fh: FileHandle,
        _lock_owner: LockOwner,
        reply: ReplyEmpty,
    ) {
        reply.ok();
    }

    fn release(
        &self,
        _req: &Request,
        ino: INodeNo,
        _fh: FileHandle,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        _flush: bool,
        reply: ReplyEmpty,
    ) {
        self.empty(self.vol.release(ino.0), reply);
    }

    fn fsync(
        &self,
        _req: &Request,
        ino: INodeNo,
        _fh: FileHandle,
        _datasync: bool,
        reply: ReplyEmpty,
    ) {
        self.empty(self.vol.fsync(ino.0), reply);
    }

    fn opendir(&self, _req: &Request, ino: INodeNo, _flags: OpenFlags, reply: ReplyOpen) {
        match self.vol.getattr(ino.0) {
            Ok(a) if a.kind == Kind::Dir => {
                let fh = self.next_fh.fetch_add(1, Ordering::Relaxed);
                self.dirs.lock().insert(fh, Listing::default());
                reply.opened(FileHandle(fh), FopenFlags::empty());
            }
            Ok(_) => reply.error(Errno::ENOTDIR),
            Err(e) => reply.error(errno(&e)),
        }
    }

    fn readdir(
        &self,
        _req: &Request,
        ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        mut reply: ReplyDirectory,
    ) {
        let mut dirs = self.dirs.lock();
        let Some(l) = dirs.get_mut(&fh.0) else {
            return reply.error(Errno::EBADF);
        };
        let mut pos = offset;
        loop {
            let (name, child, k): (&[u8], Ino, Kind) = match pos {
                0 => (b".", ino.0, Kind::Dir),
                1 => match self.vol.parent(ino.0) {
                    Ok(p) => (b"..", p, Kind::Dir),
                    Err(e) => return reply.error(errno(&e)),
                },
                _ => {
                    let i = (pos - 2) as usize;
                    while i >= l.entries.len() && !l.done {
                        let after = l.entries.last().map(|e| e.0.clone());
                        match self.vol.readdir(ino.0, after.as_deref(), DIR_PAGE) {
                            Ok(page) => {
                                l.done = page.len() < DIR_PAGE;
                                l.entries
                                    .extend(page.into_iter().map(|e| (e.name, e.ino, e.kind)));
                            }
                            Err(e) => return reply.error(errno(&e)),
                        }
                    }
                    match l.entries.get(i) {
                        Some((n, c, k)) => (n.as_slice(), *c, *k),
                        None => break,
                    }
                }
            };
            if reply.add(INodeNo(child), pos + 1, kind(k), OsStr::from_bytes(name)) {
                break;
            }
            pos += 1;
        }
        reply.ok();
    }

    fn releasedir(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        _flags: OpenFlags,
        reply: ReplyEmpty,
    ) {
        self.dirs.lock().remove(&fh.0);
        reply.ok();
    }

    fn fsyncdir(
        &self,
        _req: &Request,
        _ino: INodeNo,
        _fh: FileHandle,
        _datasync: bool,
        reply: ReplyEmpty,
    ) {
        self.empty(self.vol.sync(), reply);
    }

    fn statfs(&self, _req: &Request, _ino: INodeNo, reply: ReplyStatfs) {
        let s = self.vol.statfs();
        reply.statfs(
            s.blocks,
            s.blocks_free,
            s.blocks_free,
            s.files,
            s.files_free,
            s.block_size,
            s.name_max,
            s.block_size,
        );
    }

    fn setxattr(
        &self,
        _req: &Request,
        ino: INodeNo,
        name: &OsStr,
        value: &[u8],
        flags: i32,
        _position: u32,
        reply: ReplyEmpty,
    ) {
        let how = if flags & libc::XATTR_CREATE != 0 {
            XattrSet::Create
        } else if flags & libc::XATTR_REPLACE != 0 {
            XattrSet::Replace
        } else {
            XattrSet::Any
        };
        let r = names::xattr_from_linux(name.as_bytes())
            .and_then(|n| self.vol.setxattr(ino.0, n, value, how));
        self.empty(r, reply);
    }

    fn getxattr(&self, _req: &Request, ino: INodeNo, name: &OsStr, size: u32, reply: ReplyXattr) {
        match names::xattr_from_linux(name.as_bytes()).and_then(|n| self.vol.getxattr(ino.0, n)) {
            Ok(v) => Self::xattr_reply(v, size, reply),
            Err(e) => reply.error(errno(&e)),
        }
    }

    fn listxattr(&self, _req: &Request, ino: INodeNo, size: u32, reply: ReplyXattr) {
        match self.vol.listxattr(ino.0) {
            Ok(names) => {
                let mut out = Vec::new();
                for n in names {
                    out.extend_from_slice(&names::xattr_to_linux(&n));
                    out.push(0);
                }
                Self::xattr_reply(out, size, reply);
            }
            Err(e) => reply.error(errno(&e)),
        }
    }

    fn removexattr(&self, _req: &Request, ino: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        let r =
            names::xattr_from_linux(name.as_bytes()).and_then(|n| self.vol.removexattr(ino.0, n));
        self.empty(r, reply);
    }

    fn access(&self, _req: &Request, _ino: INodeNo, _mask: AccessFlags, reply: ReplyEmpty) {
        // `default_permissions`: the kernel checks modes itself.
        reply.ok();
    }

    fn create(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        mode: u32,
        umask: u32,
        _flags: i32,
        reply: ReplyCreate,
    ) {
        let r = self
            .create_node(parent, name, Kind::File, mode, umask)
            .and_then(|a| self.vol.open(a.ino).map(|()| a));
        match r {
            Ok(a) => reply.created(
                &TTL,
                &file_attr(&a),
                Generation(a.generation),
                FileHandle(0),
                FopenFlags::FOPEN_KEEP_CACHE,
            ),
            Err(e) => reply.error(errno(&e)),
        }
    }
}

#[cfg(test)]
mod mount_policy_tests {
    use super::*;

    #[test]
    fn requests_every_workspace_security_option() {
        assert_eq!(
            security_mount_options(),
            [MountOption::NoDev, MountOption::NoSuid, MountOption::NoExec,]
        );
    }
}
