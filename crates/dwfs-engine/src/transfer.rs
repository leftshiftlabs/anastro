//! A branch's local state carried to another runner in a live move (§13.7):
//! the journal and the per-inode data files, which hold the local layer and
//! everything not yet sealed. Snapshots carry the shared layer; this carries
//! what the machine's processes hold outside them, so they find it in place
//! on the new host.
//!
//! [`Export`] copies it while the machine runs, recording what changes
//! meanwhile ([`Volume::export_local`]); once the volume is read-only, in the
//! move's pause, only those changes and the journal's tail go
//! ([`Export::finish`]). [`Import`] writes the chunks into a staging
//! directory on the target, and [`install`] puts a complete one in place of
//! the branch's local state, for the mount that follows to resume.
//!
//! A chunk is a run of records, each a tag byte and little-endian fields:
//! `Begin`; `Data {ino, cut, len}` (cut the file to `cut`, then size it to
//! `len`); `Bytes {ino, off, data}`; `Meta {name, off, whole, data}` (a
//! journal file); `Present {inos, names}` (the rest go); `Done`.

use std::collections::{HashMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::ErrorKind;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};

use uuid::Uuid;

use crate::data::Changed;
use crate::error::{Error, Result};
use crate::model::{BLOCK_SIZE, Ino};
use crate::volume::Volume;

const BEGIN: u8 = 1;
const DATA: u8 = 2;
const BYTES: u8 = 3;
const META: u8 = 4;
const PRESENT: u8 = 5;
const DONE: u8 = 6;

/// The most one record carries.
const PIECE: u64 = 1 << 20;
/// The journal files a volume directory holds besides `data/`.
const META_FILES: [&str; 3] = ["journal.v2", "journal", "journal.v1"];

fn volume_dir(state_dir: &Path, branch: Uuid) -> PathBuf {
    state_dir.join("volumes").join(branch.to_string())
}

fn staged_dir(state_dir: &Path, branch: Uuid) -> PathBuf {
    state_dir.join("staged").join(branch.to_string())
}

fn complete_marker(state_dir: &Path, branch: Uuid) -> PathBuf {
    state_dir.join("staged").join(format!("{branch}.complete"))
}

enum Item {
    Begin,
    /// A data file from `next` on: all of it, or only `blocks`.
    File {
        ino: Ino,
        cut: Option<u64>,
        blocks: Option<VecDeque<u64>>,
        next: u64,
        started: bool,
    },
    Meta {
        name: &'static str,
        next: u64,
        whole: bool,
    },
    Present,
    Done,
}

/// The source's side.
pub struct Export {
    dir: PathBuf,
    items: VecDeque<Item>,
    /// Each journal file as sent: its identity and how much of it.
    sent: HashMap<&'static str, (u64, u64, u64)>,
    finished: bool,
}

impl Volume {
    /// Starts copying this read-write volume's local state: everything as it
    /// is, recording what changes from now on.
    pub fn export_local(&self) -> Result<Export> {
        let d = self.data_files()?;
        d.track();
        let dir = d
            .dir()
            .parent()
            .ok_or_else(|| Error::Other("a data directory with no volume".into()))?
            .to_owned();
        let mut items = VecDeque::from([Item::Begin]);
        let mut inos = d.list()?;
        inos.sort_unstable();
        items.extend(inos.into_iter().map(|ino| Item::File {
            ino,
            cut: Some(0),
            blocks: None,
            next: 0,
            started: false,
        }));
        items.extend(META_FILES.iter().map(|name| Item::Meta {
            name,
            next: 0,
            whole: true,
        }));
        Ok(Export {
            dir,
            items,
            sent: HashMap::new(),
            finished: false,
        })
    }
}

impl Export {
    /// Once the volume is read-only: what changed since
    /// [`Volume::export_local`], the journal, and which files there are.
    pub fn finish(&mut self, vol: &Volume) -> Result<()> {
        if !vol.is_read_only() {
            return Err(Error::Other(
                "the rest of a volume's local state goes once it's read-only".into(),
            ));
        }
        let d = vol.data_files()?;
        let changes = d
            .take_changes()
            .ok_or_else(|| Error::Other("no export of this volume is under way".into()))?;
        let mut changes: Vec<(Ino, Changed)> = changes.into_iter().collect();
        changes.sort_unstable_by_key(|(ino, _)| *ino);
        // Whatever the first pass hadn't sent yet goes whole.
        let pending: Vec<Item> = self
            .items
            .drain(..)
            .filter(|i| matches!(i, Item::Begin | Item::File { .. }))
            .collect();
        self.items.extend(pending);
        for (ino, c) in changes {
            self.items.push_back(Item::File {
                ino,
                cut: c.cut,
                blocks: Some(c.blocks.into_iter().collect()),
                next: 0,
                started: false,
            });
        }
        for name in META_FILES {
            let (next, whole) = match (fs::metadata(self.dir.join(name)), self.sent.get(name)) {
                (Ok(m), Some(&(dev, ino, len)))
                    if (m.dev(), m.ino()) == (dev, ino) && m.len() >= len =>
                {
                    (len, false)
                }
                _ => (0, true),
            };
            self.items.push_back(Item::Meta { name, next, whole });
        }
        self.items.push_back(Item::Present);
        self.items.push_back(Item::Done);
        self.finished = true;
        Ok(())
    }

    /// The next chunk, of about `max` bytes; empty once there's nothing
    /// left until [`Self::finish`], or after it.
    pub fn next_chunk(&mut self, max: usize) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        while out.len() < max {
            let Some(item) = self.items.front_mut() else {
                break;
            };
            let room = (max - out.len()).max(BLOCK_SIZE as usize) as u64;
            match item {
                Item::Begin => {
                    out.push(BEGIN);
                    self.items.pop_front();
                }
                Item::Done => {
                    out.push(DONE);
                    self.items.pop_front();
                }
                Item::Present => {
                    let data = self.dir.join("data");
                    let mut inos = Vec::new();
                    for e in fs::read_dir(&data)? {
                        if let Ok(i) = e?.file_name().to_string_lossy().parse::<u64>() {
                            inos.push(i);
                        }
                    }
                    let names: Vec<&str> = META_FILES
                        .into_iter()
                        .filter(|n| self.dir.join(n).exists())
                        .collect();
                    out.push(PRESENT);
                    out.extend((inos.len() as u32).to_le_bytes());
                    for i in inos {
                        out.extend(i.to_le_bytes());
                    }
                    out.push(names.len() as u8);
                    for n in names {
                        out.push(n.len() as u8);
                        out.extend(n.as_bytes());
                    }
                    self.items.pop_front();
                }
                Item::Meta { name, next, whole } => {
                    let path = self.dir.join(*name);
                    let f = match File::open(&path) {
                        Ok(f) => f,
                        Err(e) if e.kind() == ErrorKind::NotFound => {
                            self.sent.remove(*name);
                            self.items.pop_front();
                            continue;
                        }
                        Err(e) => return Err(e.into()),
                    };
                    let m = f.metadata()?;
                    let n = m.len().saturating_sub(*next).min(room).min(PIECE);
                    let mut buf = vec![0; n as usize];
                    f.read_exact_at(&mut buf, *next)?;
                    out.push(META);
                    out.push(name.len() as u8);
                    out.extend(name.as_bytes());
                    out.extend(next.to_le_bytes());
                    out.push(u8::from(*whole));
                    out.extend((n as u32).to_le_bytes());
                    out.extend(&buf);
                    *next += n;
                    *whole = false;
                    self.sent.insert(name, (m.dev(), m.ino(), *next));
                    if *next >= m.len() {
                        self.items.pop_front();
                    }
                }
                Item::File {
                    ino,
                    cut,
                    blocks,
                    next,
                    started,
                } => {
                    let path = self.dir.join("data").join(ino.to_string());
                    let f = match File::open(&path) {
                        Ok(f) => f,
                        // Gone: `Present` says so.
                        Err(e) if e.kind() == ErrorKind::NotFound => {
                            self.items.pop_front();
                            continue;
                        }
                        Err(e) => return Err(e.into()),
                    };
                    let len = f.metadata()?.len();
                    if !*started {
                        out.push(DATA);
                        out.extend(ino.to_le_bytes());
                        out.extend(cut.unwrap_or(u64::MAX).to_le_bytes());
                        out.extend(len.to_le_bytes());
                        *started = true;
                    }
                    let range = match blocks {
                        Some(b) => loop {
                            match b.front() {
                                Some(&idx) if idx * BLOCK_SIZE < len => {
                                    b.pop_front();
                                    let off = idx * BLOCK_SIZE;
                                    break Some((off, (len - off).min(BLOCK_SIZE)));
                                }
                                Some(_) => b.clear(),
                                None => break None,
                            }
                        },
                        None => next_data(&f, *next, len)?.map(|(start, end)| {
                            let n = (end - start).min(room).min(PIECE);
                            *next = start + n;
                            (start, n)
                        }),
                    };
                    let Some((off, n)) = range else {
                        self.items.pop_front();
                        continue;
                    };
                    let mut buf = vec![0; n as usize];
                    f.read_exact_at(&mut buf, off)?;
                    out.push(BYTES);
                    out.extend(ino.to_le_bytes());
                    out.extend(off.to_le_bytes());
                    out.extend((n as u32).to_le_bytes());
                    out.extend(&buf);
                }
            }
        }
        Ok(out)
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// Whether [`Self::finish`] ran and everything after it went.
    pub fn is_done(&self) -> bool {
        self.finished && self.items.is_empty()
    }
}

/// The next range holding data in `[from, len)`, skipping holes where the
/// filesystem reports them.
fn next_data(f: &File, from: u64, len: u64) -> Result<Option<(u64, u64)>> {
    if from >= len {
        return Ok(None);
    }
    use rustix::fs::{SeekFrom, seek};
    let start = match seek(f, SeekFrom::Data(from)) {
        Ok(s) => s,
        Err(rustix::io::Errno::NXIO) => return Ok(None),
        // No hole reporting: all of it.
        Err(rustix::io::Errno::INVAL) => return Ok(Some((from, len))),
        Err(e) => return Err(std::io::Error::from(e).into()),
    };
    if start >= len {
        return Ok(None);
    }
    let end = seek(f, SeekFrom::Hole(start)).map_or(len, |e| e.min(len));
    Ok(Some((start, end)))
}

/// The target's side: chunks from an [`Export`], in order, into the
/// branch's staging directory.
pub struct Import {
    state_dir: PathBuf,
    branch: Uuid,
    dir: PathBuf,
    /// The data file records are going to; they come a file at a time.
    file: Option<(Ino, File)>,
    done: bool,
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8]> {
        if self.0.len() < n {
            return Err(Error::corrupt("a local state chunk ends mid-record"));
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().expect("4 bytes"),
        ))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(
            self.take(8)?.try_into().expect("8 bytes"),
        ))
    }
    fn name(&mut self) -> Result<&'static str> {
        let n = self.u8()? as usize;
        let name = self.take(n)?;
        META_FILES
            .into_iter()
            .find(|m| m.as_bytes() == name)
            .ok_or_else(|| Error::corrupt("a local state chunk names an unknown file"))
    }
    fn bytes(&mut self) -> Result<&[u8]> {
        let n = self.u32()? as u64;
        if n > PIECE {
            return Err(Error::corrupt("a local state record is too large"));
        }
        self.take(n as usize)
    }
}

impl Import {
    pub fn new(state_dir: &Path, branch: Uuid) -> Self {
        Self {
            state_dir: state_dir.to_owned(),
            branch,
            dir: staged_dir(state_dir, branch),
            file: None,
            done: false,
        }
    }

    fn file(&mut self, ino: Ino) -> Result<&File> {
        if self.file.as_ref().is_none_or(|(i, _)| *i != ino) {
            let f = OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(self.dir.join("data").join(ino.to_string()))?;
            self.file = Some((ino, f));
        }
        Ok(&self.file.as_ref().expect("just opened").1)
    }

    /// Applies one chunk; true once the export's `Done` is in, synced, and
    /// ready to [`install`].
    pub fn apply(&mut self, chunk: &[u8]) -> Result<bool> {
        let mut r = Reader(chunk);
        while !r.0.is_empty() {
            if self.done {
                return Err(Error::corrupt("local state after its end"));
            }
            match r.u8()? {
                BEGIN => {
                    discard(&self.state_dir, self.branch)?;
                    self.file = None;
                    fs::create_dir_all(self.dir.join("data"))?;
                }
                DATA => {
                    let (ino, cut, len) = (r.u64()?, r.u64()?, r.u64()?);
                    let f = self.file(ino)?;
                    if cut != u64::MAX {
                        f.set_len(cut.min(f.metadata()?.len()))?;
                    }
                    f.set_len(len)?;
                }
                BYTES => {
                    let (ino, off) = (r.u64()?, r.u64()?);
                    let data = r.bytes()?;
                    self.file(ino)?.write_all_at(data, off)?;
                }
                META => {
                    let name = r.name()?;
                    let (off, whole) = (r.u64()?, r.u8()? != 0);
                    let data = r.bytes()?;
                    let f = OpenOptions::new()
                        .create(true)
                        .truncate(false)
                        .write(true)
                        .open(self.dir.join(name))?;
                    if whole {
                        f.set_len(0)?;
                    }
                    f.write_all_at(data, off)?;
                    f.set_len(off + data.len() as u64)?;
                }
                PRESENT => {
                    let n = r.u32()? as usize;
                    let mut inos = std::collections::HashSet::new();
                    for _ in 0..n {
                        inos.insert(r.u64()?.to_string());
                    }
                    let mut names = Vec::new();
                    for _ in 0..r.u8()? {
                        names.push(r.name()?);
                    }
                    self.file = None;
                    for e in fs::read_dir(self.dir.join("data"))? {
                        let e = e?;
                        if !inos.contains(e.file_name().to_string_lossy().as_ref()) {
                            fs::remove_file(e.path())?;
                        }
                    }
                    for m in META_FILES {
                        if !names.contains(&m) {
                            match fs::remove_file(self.dir.join(m)) {
                                Err(e) if e.kind() != ErrorKind::NotFound => return Err(e.into()),
                                _ => {}
                            }
                        }
                    }
                }
                DONE => {
                    self.file = None;
                    let data = self.dir.join("data");
                    for e in fs::read_dir(&data)? {
                        File::open(e?.path())?.sync_all()?;
                    }
                    File::open(&data)?.sync_all()?;
                    for m in META_FILES {
                        if let Ok(f) = File::open(self.dir.join(m)) {
                            f.sync_all()?;
                        }
                    }
                    File::open(&self.dir)?.sync_all()?;
                    let marker = complete_marker(&self.state_dir, self.branch);
                    File::create(&marker)?.sync_all()?;
                    File::open(marker.parent().expect("staged/"))?.sync_all()?;
                    self.done = true;
                }
                _ => return Err(Error::corrupt("a local state record of an unknown kind")),
            }
        }
        Ok(self.done)
    }
}

/// Drops whatever is staged for `branch`.
pub fn discard(state_dir: &Path, branch: Uuid) -> Result<()> {
    for r in [
        fs::remove_file(complete_marker(state_dir, branch)),
        fs::remove_dir_all(staged_dir(state_dir, branch)),
    ] {
        match r {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    Ok(())
}

/// Puts a complete staged copy in place of `branch`'s local state; false if
/// there's none.
pub fn install(state_dir: &Path, branch: Uuid) -> Result<bool> {
    if !complete_marker(state_dir, branch).exists() {
        discard(state_dir, branch)?;
        return Ok(false);
    }
    let to = volume_dir(state_dir, branch);
    match fs::remove_dir_all(&to) {
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    let volumes = state_dir.join("volumes");
    fs::create_dir_all(&volumes)?;
    fs::rename(staged_dir(state_dir, branch), &to)?;
    File::open(&volumes)?.sync_all()?;
    discard(state_dir, branch)?;
    Ok(true)
}
