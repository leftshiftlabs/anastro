//! `Fs.Diff` and the file browser on this host (§13.11): two snapshots of a
//! lineage compared, or one read by path, with the lineage's key, which the
//! keyless control plane never holds.
//!
//! A machine mounted here reads with its own volume, which holds what it
//! sealed before that became Portable. Otherwise the runner takes read-only
//! leases on the snapshots (the control plane grants the host that for the
//! call), unwraps the LMK with one, and reads them without mounting
//! anything; the leases are released after.
//!
//! A diff is cached per `(a, b)` under `<state>/diffs/<lineage>/`, sealed
//! with a key from the LMK; snapshots never change, so neither do diffs.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use anastro_agent_proto::dwfsd::{DiffRequest, Grep, ReadRequest};
use anastro_api_types::machines::{
    FsChange, FsChangeKind, FsDiff, FsDirEntry, FsEntry, FsGrep, FsKind, FsMatch, FsMatchRange,
};
use anastro_dwfs_engine::browse::{Change, Item, PathChange, SnapshotTree};
use anastro_dwfs_engine::crypto::{KeyKind, KeyProvider, UnwrapRequest, VolumeKeys};
use anastro_dwfs_engine::ids::SnapshotId;
use anastro_dwfs_engine::model::{Ino, Kind};
use anastro_dwfs_engine::volume::DEFAULT_COMPACT_AT;
use anastro_dwfs_engine::{Errno, Error, Mode, Volume, VolumeOptions};
use axum::http::StatusCode;
use data_encoding::BASE64;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::control::Lease;
use crate::runner::{RunError, Runner};
use crate::store::{self, Access, Keyd, LeaseCell, Locations, Renewed};

/// `FsDiff.diff` stops here.
pub const PATCH_MAX: usize = 1 << 20;
/// Text files up to this size get a unified diff.
pub const TEXT_MAX: u64 = 256 << 10;
/// A directory listing stops here.
const ENTRIES_MAX: usize = 10_000;
/// A search's matches stop here.
const MATCHES_MAX: usize = 200;
/// A search looks at this many entries at most.
const SEARCH_VISIT_MAX: usize = 100_000;
/// A content search reads files up to this size, …
pub const GREP_FILE_MAX: u64 = 1 << 20;
/// … this much of them in all, …
const GREP_READ_MAX: u64 = 256 << 20;
/// … for this long, and stops at this many lines.
const GREP_TIME: Duration = Duration::from_secs(10);
pub const GREP_MATCHES_MAX: usize = 500;
/// A matched line's text is cut here.
const GREP_LINE_MAX: usize = 1000;
/// Directories a content search leaves out: what tools put there, not code
/// written (T3 Code's leaves out what git ignores).
const GREP_SKIP: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    ".venv",
    "__pycache__",
    ".direnv",
];
/// Cached diffs kept per lineage.
const CACHE_KEEP: usize = 256;
const CACHE_VERSION: &str = "v1";

/// A volume to read snapshots with, and the leases it was opened under.
struct View {
    vol: Arc<Volume>,
    lineage: Uuid,
    leases: Vec<Uuid>,
}

fn parse(id: &str) -> Result<SnapshotId, RunError> {
    id.parse().map_err(|_| {
        RunError::new(
            StatusCode::BAD_REQUEST,
            format!("{id:?} isn't a snapshot ID"),
        )
    })
}

fn engine(e: Error) -> RunError {
    match e {
        Error::Fs(Errno::NoEnt) => RunError::new(StatusCode::NOT_FOUND, "no such file"),
        Error::Fs(Errno::NotDir) => RunError::new(
            StatusCode::NOT_FOUND,
            "a part of the path isn't a directory",
        ),
        Error::Key(e) => RunError::new(StatusCode::BAD_REQUEST, e),
        e => RunError::internal(format!("dwfs: {e}")),
    }
}

impl Runner {
    async fn view(&self, machine: Option<Uuid>, snaps: &[SnapshotId]) -> Result<View, RunError> {
        if let Some(m) = machine.and_then(|m| self.mounted(m)) {
            let lineage = m.lineage();
            let mut ours = true;
            for s in snaps {
                let snap = self
                    .cp
                    .snapshot(&s.to_string())
                    .await
                    .map_err(|e| RunError::upstream("GetSnapshot", e))?;
                ours &= snap.lineage == lineage;
            }
            if ours {
                return Ok(View {
                    vol: m.volume().clone(),
                    lineage,
                    leases: Vec::new(),
                });
            }
        }
        let mut leases: Vec<Lease> = Vec::new();
        let mut ids: Vec<SnapshotId> = snaps.to_vec();
        ids.dedup();
        for s in &ids {
            match self.cp.acquire_ro(&s.to_string()).await {
                Ok(l) => leases.push(l),
                Err(e) => {
                    self.release_all(leases.iter().map(|l| l.id).collect())
                        .await;
                    return Err(RunError::upstream("AcquireLease", e));
                }
            }
        }
        let held: Vec<Uuid> = leases.iter().map(|l| l.id).collect();
        match self.open_ro(&leases, ids[0]).await {
            Ok(vol) => Ok(View {
                vol,
                lineage: leases[0].lineage,
                leases: held,
            }),
            Err(e) => {
                self.release_all(held).await;
                Err(e)
            }
        }
    }

    pub(crate) async fn open_ro(
        &self,
        leases: &[Lease],
        base: SnapshotId,
    ) -> Result<Arc<Volume>, RunError> {
        let lease = &leases[0];
        if leases.iter().any(|l| l.lineage != lease.lineage) {
            return Err(RunError::new(
                StatusCode::BAD_REQUEST,
                "the snapshots are of different lineages",
            ));
        }
        let wrapped = lease
            .wrapped_lmk
            .as_deref()
            .ok_or_else(|| {
                RunError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "the catalog has no wrapped LMK for this lineage yet",
                )
            })
            .and_then(|w| {
                BASE64
                    .decode(w.as_bytes())
                    .map_err(|_| RunError::new(StatusCode::BAD_GATEWAY, "wrapped LMK"))
            })?;
        let lmk = Keyd(self.cp.clone())
            .unwrap(UnwrapRequest {
                lease_token: &lease.token,
                kind: KeyKind::Lmk,
                org: lease.org,
                lineage: lease.lineage,
                wrapped: &wrapped,
            })
            .await
            .map_err(|e| RunError::new(StatusCode::BAD_GATEWAY, format!("unwrapping: {e}")))?;
        let access = store::access(lease).map_err(|e| RunError::internal(format!("{e:#}")))?;
        let renewed = match &access {
            Some(Access::S3 { credential, .. }) => Some(Renewed::new(credential)),
            _ => None,
        };
        let mut remote = access
            .as_ref()
            .map(|a| store::remote(a, lease.org, renewed, self.handle.clone()))
            .transpose()?;
        let cell: LeaseCell = Arc::new(RwLock::new(lease.clone()));
        if let Some(peer) = self.peer_client()
            && let Some(remote_reader) = remote.take()
        {
            let providers = self
                .cp
                .snapshot(&base.to_string())
                .await
                .map(|s| s.providers)
                .unwrap_or_default();
            remote = Some(
                remote_reader
                    .with_peers(Arc::new(crate::peer::Sources::new(
                        peer,
                        cell.clone(),
                        providers,
                    )))
                    .with_object_cache(&self.settings.state_dir),
            );
        }
        let locations = Arc::new(Locations {
            cp: self.cp.clone(),
            lease: cell,
            handle: self.handle.clone(),
        });
        let s = self.settings.clone();
        let (org, lineage) = (lease.org, lease.lineage);
        let vol = tokio::task::spawn_blocking(move || {
            Volume::mount(VolumeOptions {
                state_dir: s.state_dir.clone(),
                org,
                lineage,
                mode: Mode::ReadOnly,
                base: Some(base),
                keys: VolumeKeys::new(&lmk, None),
                remote,
                locations: Some(locations as _),
                pack_size: s.pack_size,
                cache: s.cache,
                owner: s.owner,
                compact_journal_at: DEFAULT_COMPACT_AT,
            })
        })
        .await?
        .map_err(engine)?;
        Ok(Arc::new(vol))
    }

    async fn release_all(&self, leases: Vec<Uuid>) {
        for id in leases {
            if let Err(e) = self.cp.release(id).await {
                tracing::warn!(lease = %id, error = format!("{e:#}"), "releasing a read-only lease");
            }
        }
    }

    pub async fn diff(&self, req: DiffRequest) -> Result<FsDiff, RunError> {
        let (a, b) = (parse(&req.from)?, parse(&req.to)?);
        let view = self.view(req.machine, &[a, b]).await?;
        let dir = self
            .settings
            .state_dir
            .join("diffs")
            .join(view.lineage.to_string());
        let vol = view.vol.clone();
        let (patch, ws) = (req.patch, req.ignore_whitespace);
        // One file's is cheap to compute again, and not worth a cache slot.
        let out = tokio::task::spawn_blocking(move || match req.path {
            Some(p) => compute(&vol, a, b, patch, ws, Some(&p)).map_err(engine),
            None => cached_diff(&vol, &dir, a, b, patch, ws),
        })
        .await;
        self.release_all(view.leases).await;
        out?
    }

    pub async fn read(&self, req: ReadRequest) -> Result<FsEntry, RunError> {
        let s = parse(&req.fs_id)?;
        let view = self.view(req.machine, &[s]).await?;
        let vol = view.vol.clone();
        let out = tokio::task::spawn_blocking(move || {
            read(&vol, s, &req.path, req.limit, req.search.as_deref())
        })
        .await;
        self.release_all(view.leases).await;
        out?
    }

    /// The lines of the text files under `path` that match `req.grep`.
    pub async fn grep(&self, req: ReadRequest) -> Result<FsGrep, RunError> {
        let re = matcher(&req.grep.clone().unwrap_or_default())?;
        let s = parse(&req.fs_id)?;
        let view = self.view(req.machine, &[s]).await?;
        let vol = view.vol.clone();
        let out = tokio::task::spawn_blocking(move || {
            let t = vol.snapshot_tree(&s).map_err(engine)?;
            let rel = req.path.trim_matches('/');
            let (ino, i) = t.lookup(rel.as_bytes()).map_err(engine)?;
            if i.kind != Kind::Dir {
                return Err(RunError::new(
                    StatusCode::BAD_REQUEST,
                    "a content search is of a directory",
                ));
            }
            let mut g = Grepping {
                re: &re,
                out: Vec::new(),
                read: 0,
                until: Instant::now() + GREP_TIME,
                truncated: false,
            };
            g.dir(&t, ino, rel, 0).map_err(engine)?;
            Ok(FsGrep {
                fs_id: s.to_string(),
                matches: g.out,
                truncated: g.truncated,
            })
        })
        .await;
        self.release_all(view.leases).await;
        out?
    }
}

/// What a content search looks for, as a regular expression.
pub fn matcher(g: &Grep) -> Result<regex::Regex, RunError> {
    let n = g.pattern.chars().count();
    if !(1..=256).contains(&n) {
        return Err(RunError::new(
            StatusCode::BAD_REQUEST,
            "search for 1 to 256 characters",
        ));
    }
    let pattern = if g.regex {
        g.pattern.clone()
    } else {
        regex::escape(&g.pattern)
    };
    let pattern = if g.whole_word {
        format!(r"\b(?:{pattern})\b")
    } else {
        pattern
    };
    regex::RegexBuilder::new(&pattern)
        .case_insensitive(!g.case_sensitive)
        .size_limit(1 << 20)
        .build()
        .map_err(|e| {
            RunError::new(
                StatusCode::BAD_REQUEST,
                format!("invalid regular expression: {e}"),
            )
        })
}

struct Grepping<'a> {
    re: &'a regex::Regex,
    out: Vec<FsMatch>,
    read: u64,
    until: Instant,
    truncated: bool,
}

impl Grepping<'_> {
    /// Search a directory's files, then its directories, in name order.
    fn dir(
        &mut self,
        t: &SnapshotTree<'_>,
        dir: Ino,
        below: &str,
        depth: usize,
    ) -> anastro_dwfs_engine::Result<()> {
        let at = |name: &str| {
            if below.is_empty() {
                name.to_owned()
            } else {
                format!("{below}/{name}")
            }
        };
        let mut dirs = Vec::new();
        for (name, child, i) in t.list(dir)? {
            if self.truncated {
                return Ok(());
            }
            let name = text(&name);
            match i.kind {
                Kind::Dir if depth < 64 && !GREP_SKIP.contains(&name.as_str()) => {
                    dirs.push((child, at(&name)));
                }
                Kind::File if i.size <= GREP_FILE_MAX => {
                    if Instant::now() > self.until || self.read + i.size > GREP_READ_MAX {
                        self.truncated = true;
                        return Ok(());
                    }
                    self.read += i.size;
                    let data = t.read(child, &i, GREP_FILE_MAX)?;
                    self.file(&at(&name), &data);
                }
                _ => {}
            }
        }
        for (child, path) in dirs {
            self.dir(t, child, &path, depth + 1)?;
        }
        Ok(())
    }

    fn file(&mut self, path: &str, data: &[u8]) {
        if data[..data.len().min(8192)].contains(&0) {
            return;
        }
        let text = String::from_utf8_lossy(data);
        for (n, line) in text.split('\n').enumerate() {
            let line = line.strip_suffix('\r').unwrap_or(line);
            let shown: &str = match line.char_indices().nth(GREP_LINE_MAX) {
                Some((cut, _)) => &line[..cut],
                None => line,
            };
            let units = |b: usize| shown[..b].encode_utf16().count() as u32;
            let ranges: Vec<FsMatchRange> = self
                .re
                .find_iter(line)
                .filter(|m| m.start() < shown.len() && m.end() > m.start())
                .map(|m| FsMatchRange {
                    start: units(m.start()),
                    end: units(m.end().min(shown.len())),
                })
                .collect();
            if ranges.is_empty() {
                continue;
            }
            if self.out.len() == GREP_MATCHES_MAX {
                self.truncated = true;
                return;
            }
            self.out.push(FsMatch {
                path: path.to_owned(),
                line: n as u64 + 1,
                text: shown.to_owned(),
                ranges,
            });
        }
    }
}

fn cached_diff(
    vol: &Volume,
    dir: &Path,
    a: SnapshotId,
    b: SnapshotId,
    patch: bool,
    ws: bool,
) -> Result<FsDiff, RunError> {
    let name = format!(
        "{a}-{b}{}",
        match (patch, ws) {
            (false, _) => "",
            (true, false) => ".patch",
            (true, true) => ".w.patch",
        }
    );
    let label = format!("diff {CACHE_VERSION} {name}");
    let path = dir.join(&name);
    if let Ok(sealed) = std::fs::read(&path) {
        match vol
            .open_private(label.as_bytes(), &sealed)
            .map_err(|e| e.to_string())
            .and_then(|j| serde_json::from_slice::<FsDiff>(&j).map_err(|e| e.to_string()))
        {
            Ok(d) => return Ok(d),
            Err(e) => tracing::warn!(path = %path.display(), error = e, "dropping a cached diff"),
        }
    }
    let d = compute(vol, a, b, patch, ws, None).map_err(engine)?;
    let sealed = vol.seal_private(
        label.as_bytes(),
        &serde_json::to_vec(&d).expect("serializes"),
    );
    if let Err(e) = keep(dir, &path, &sealed) {
        tracing::warn!(path = %path.display(), error = %e, "caching a diff");
    }
    Ok(d)
}

fn keep(dir: &Path, path: &PathBuf, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".{}.tmp", Uuid::now_v7()));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)?;
    let mut files: Vec<_> = std::fs::read_dir(dir)?
        .filter_map(|e| {
            let e = e.ok()?;
            Some((e.metadata().ok()?.modified().ok()?, e.path()))
        })
        .collect();
    if files.len() > CACHE_KEEP {
        files.sort();
        for (_, p) in &files[..files.len() - CACHE_KEEP] {
            let _ = std::fs::remove_file(p);
        }
    }
    Ok(())
}

fn kind(k: Kind) -> FsKind {
    match k {
        Kind::File => FsKind::File,
        Kind::Dir => FsKind::Dir,
        Kind::Symlink => FsKind::Symlink,
        Kind::Fifo => FsKind::Fifo,
        Kind::Socket => FsKind::Socket,
    }
}

fn text(p: &[u8]) -> String {
    String::from_utf8_lossy(p).into_owned()
}

pub fn compute(
    vol: &Volume,
    a: SnapshotId,
    b: SnapshotId,
    patch: bool,
    ws: bool,
    path: Option<&str>,
) -> anastro_dwfs_engine::Result<FsDiff> {
    let mut changes = vol.diff_paths(&a, &b)?;
    if let Some(p) = path {
        let p = p.trim_matches('/').as_bytes();
        changes.retain(|c| c.path == p);
    }
    let mut out = FsDiff {
        from: a.to_string(),
        to: b.to_string(),
        changes: changes
            .iter()
            .map(|c| {
                let item = c.new.as_ref().or(c.old.as_ref()).expect("a side");
                FsChange {
                    path: text(&c.path),
                    from: c.from.as_deref().map(text),
                    change: match c.change {
                        Change::Added => FsChangeKind::Added,
                        Change::Deleted => FsChangeKind::Deleted,
                        Change::Modified => FsChangeKind::Modified,
                        Change::Renamed => FsChangeKind::Renamed,
                    },
                    kind: kind(item.kind),
                    content: c.content,
                    size_before: c.old.as_ref().map(|i| i.size),
                    size_after: c.new.as_ref().map(|i| i.size),
                    mode_before: c.old.as_ref().map(|i| i.mode.into()),
                    mode_after: c.new.as_ref().map(|i| i.mode.into()),
                }
            })
            .collect(),
        diff: String::new(),
        truncated: false,
    };
    if patch {
        let (ta, tb) = (vol.snapshot_tree(&a)?, vol.snapshot_tree(&b)?);
        for c in &changes {
            let piece = describe(&ta, &tb, c, ws)?;
            if out.diff.len() + piece.len() > PATCH_MAX {
                out.truncated = true;
                break;
            }
            out.diff.push_str(&piece);
        }
    }
    Ok(out)
}

/// A side's contents, if it's a text file small enough to diff.
fn contents(t: &SnapshotTree<'_>, i: &Item) -> anastro_dwfs_engine::Result<Option<String>> {
    if i.kind != Kind::File || i.size > TEXT_MAX {
        return Ok(None);
    }
    let Some(inode) = t.inode(i.ino)? else {
        return Ok(None);
    };
    let bytes = t.read(i.ino, &inode, TEXT_MAX)?;
    if bytes.contains(&0) {
        return Ok(None);
    }
    Ok(String::from_utf8(bytes).ok())
}

fn target(t: &SnapshotTree<'_>, i: &Item) -> anastro_dwfs_engine::Result<String> {
    match t.inode(i.ino)? {
        Some(inode) => Ok(text(&t.read(i.ino, &inode, 4096)?)),
        None => Ok(String::new()),
    }
}

/// `FsDiff.diff`'s part for one change: a unified diff for text files, a
/// line for anything else.
fn describe(
    ta: &SnapshotTree<'_>,
    tb: &SnapshotTree<'_>,
    c: &PathChange,
    ws: bool,
) -> anastro_dwfs_engine::Result<String> {
    let path = text(&c.path);
    let item = c.new.as_ref().or(c.old.as_ref()).expect("a side");
    let mut s = String::new();
    if item.kind == Kind::Dir {
        match c.change {
            Change::Added => s.push_str(&format!("new directory {path}/\n")),
            Change::Deleted => s.push_str(&format!("deleted directory {path}/\n")),
            _ => {}
        }
    }
    if c.change == Change::Renamed {
        let from = c.from.as_deref().map(text).unwrap_or_default();
        s.push_str(&format!("renamed {from} -> {path}\n"));
    }
    if let (Some(o), Some(n)) = (&c.old, &c.new)
        && o.mode != n.mode
    {
        s.push_str(&format!("mode {path}: {:o} -> {:o}\n", o.mode, n.mode));
    }
    if item.kind == Kind::Dir || !c.content {
        return Ok(s);
    }
    if item.kind == Kind::Symlink {
        let o = c.old.as_ref().map(|i| target(ta, i)).transpose()?;
        let n = c.new.as_ref().map(|i| target(tb, i)).transpose()?;
        s.push_str(&format!(
            "symlink {path}: {} -> {}\n",
            o.as_deref().unwrap_or("(none)"),
            n.as_deref().unwrap_or("(none)")
        ));
        return Ok(s);
    }
    let old = match &c.old {
        Some(i) => contents(ta, i)?,
        None => Some(String::new()),
    };
    let new = match &c.new {
        Some(i) => contents(tb, i)?,
        None => Some(String::new()),
    };
    match (old, new) {
        (Some(o), Some(n)) => {
            let from = c.from.as_deref().map(text).unwrap_or_else(|| path.clone());
            let a = if c.old.is_some() {
                format!("a/{from}")
            } else {
                "/dev/null".into()
            };
            let b = if c.new.is_some() {
                format!("b/{path}")
            } else {
                "/dev/null".into()
            };
            let d = similar::TextDiff::configure()
                .timeout(std::time::Duration::from_secs(1))
                .whitespace_mode(if ws {
                    similar::WhitespaceMode::IgnoreAll
                } else {
                    similar::WhitespaceMode::Exact
                })
                .diff_lines(&o, &n);
            let unified = d
                .unified_diff()
                .context_radius(3)
                .header(&a, &b)
                .to_string();
            // No hunks (an empty file, or only whitespace changed): the
            // header still says it's text.
            if unified.is_empty() {
                s.push_str(&format!("--- {a}\n+++ {b}\n"));
            }
            s.push_str(&unified);
        }
        _ => {
            let what = match c.change {
                Change::Added => "added",
                Change::Deleted => "deleted",
                _ => "changed",
            };
            s.push_str(&format!("binary or large file {path} {what}\n"));
        }
    }
    Ok(s)
}

fn read(
    vol: &Volume,
    s: SnapshotId,
    path: &str,
    limit: u64,
    search: Option<&str>,
) -> Result<FsEntry, RunError> {
    let t = vol.snapshot_tree(&s).map_err(engine)?;
    let rel = path.trim_matches('/');
    let (ino, i) = t.lookup(rel.as_bytes()).map_err(engine)?;
    let mut e = FsEntry {
        fs_id: s.to_string(),
        path: rel.to_owned(),
        kind: kind(i.kind),
        size: i.size,
        mode: i.mode.into(),
        mtime: OffsetDateTime::from_unix_timestamp_nanos(i.mtime.into())
            .unwrap_or(OffsetDateTime::UNIX_EPOCH),
        entries: None,
        content: None,
        truncated: false,
    };
    match i.kind {
        Kind::Dir if let Some(q) = search => {
            let (matches, more) = find(&t, ino, q).map_err(engine)?;
            e.entries = Some(matches);
            e.truncated = more;
        }
        Kind::Dir => {
            let mut list = t.list(ino).map_err(engine)?;
            e.truncated = list.len() > ENTRIES_MAX;
            list.truncate(ENTRIES_MAX);
            e.entries = Some(
                list.into_iter()
                    .map(|(name, _, i)| FsDirEntry {
                        name: text(&name),
                        kind: kind(i.kind),
                        size: i.size,
                    })
                    .collect(),
            );
        }
        Kind::File | Kind::Symlink => {
            let data = t.read(ino, &i, limit).map_err(engine)?;
            e.truncated = i.size > limit;
            e.content = Some(BASE64.encode(&data));
        }
        _ => {}
    }
    Ok(e)
}

/// What's under `dir` whose name contains `q`, ignoring case (its path
/// below `dir`, if `q` has a `/`), shallowest first, each named by that
/// path; whether there were more, past [`MATCHES_MAX`] or
/// [`SEARCH_VISIT_MAX`] entries looked at.
fn find(
    t: &SnapshotTree<'_>,
    dir: Ino,
    q: &str,
) -> anastro_dwfs_engine::Result<(Vec<FsDirEntry>, bool)> {
    let needle = q.to_lowercase();
    let by_path = needle.contains('/');
    let mut out = Vec::new();
    let mut seen = 0;
    let mut queue = VecDeque::from([(dir, String::new())]);
    while let Some((ino, below)) = queue.pop_front() {
        for (name, child, i) in t.list(ino)? {
            seen += 1;
            if seen > SEARCH_VISIT_MAX {
                return Ok((out, true));
            }
            let name = text(&name);
            let path = if below.is_empty() {
                name.clone()
            } else {
                format!("{below}/{name}")
            };
            let hay = if by_path { &path } else { &name };
            if hay.to_lowercase().contains(&needle) {
                if out.len() == MATCHES_MAX {
                    return Ok((out, true));
                }
                out.push(FsDirEntry {
                    name: path.clone(),
                    kind: kind(i.kind),
                    size: i.size,
                });
            }
            if i.kind == Kind::Dir {
                queue.push_back((child, path));
            }
        }
    }
    Ok((out, false))
}
