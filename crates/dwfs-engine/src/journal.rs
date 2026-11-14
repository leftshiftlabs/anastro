//! The open tree's journal (§13.6): every change to a volume's metadata
//! overlay and dirty-block sets, appended in order, so a restarted `dwfsd`
//! comes back to the same tree. File data lives in per-inode data files; the
//! journal records which of their blocks hold data.
//!
//! Frames are `u32 LE length, u32 LE crc32, postcard record`. Replay truncates
//! an incomplete final frame, but rejects a complete corrupt frame. A `Sealed`
//! record is a seal's commit point: the overlay before it is in that snapshot.
//! Writes are buffered (NFS `UNSTABLE`); [`Journal::sync`] makes them durable
//! (`fsync`, `F_FULLFSYNC` on macOS).
//!
//! Version 2 uses `journal.v2`. Migration first writes that file and an
//! archival `journal.v1`, then atomically replaces the old `journal` with a
//! v1 header and a rollback guard. The guard is a record old readers can
//! decode, but it names a deliberately nonexistent snapshot. An old binary
//! therefore fails the mount instead of replaying stale v1 state. Until the
//! guarded `journal` is installed, the old journal remains authoritative and
//! a retry rebuilds both versioned files from it. Once it is installed,
//! `journal.v2` is authoritative and its absence is a hard error.

use std::borrow::Borrow;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::{Errno, Error, Result};
use crate::ids::SnapshotId;
use crate::model::{Entry, key};

const VERSION: u32 = 2;
const LEGACY_VERSION: u32 = 1;
const JOURNAL: &str = "journal.v2";
const LEGACY_JOURNAL: &str = "journal";
const LEGACY_ARCHIVE: &str = "journal.v1";
const ROLLBACK_GUARD_SNAPSHOT: SnapshotId = SnapshotId([0xff; 32]);
const ROLLBACK_TOMBSTONE: &[u8] = b"DWFS journal v2 rollback guard\n";
#[cfg(test)]
const FLUSH_AT: usize = 1 << 20;
// Normal seals compact at 64 MiB. The absolute limits bound disk and replay
// work. Normal mutations stop below them, leaving a fixed reserve for a seal
// commit and for opening journals written by an older build. Compaction itself
// is an out-of-place replacement, so it does not consume space in the old
// journal and can recover a journal at the normal ceiling.
const MAX_JOURNAL_BYTES: u64 = 128 << 20;
const MAX_JOURNAL_RECORDS: u64 = 1 << 20;
const MAX_JOURNAL_OPERATIONS: u64 = 1 << 20;
// Current records are at most 1 MiB PutBatch frames. Keep room for record
// overhead and journals written by older builds, but never allocate from the
// on-disk u32 length without this smaller check.
const MAX_JOURNAL_FRAME_PAYLOAD: u64 = 2 << 20;
// A rewrite expands PutBatch operations into individual records. Sixteen
// bytes per admitted operation covers the extra enum, length, checksum, and
// framing bytes; another maximum frame covers the checkpoint commit itself.
const RECOVERY_BYTE_RESERVE: u64 = (16 * MAX_JOURNAL_OPERATIONS) + MAX_JOURNAL_FRAME_PAYLOAD + 8;
const RECOVERY_RECORD_RESERVE: u64 = 16;
const RECOVERY_OPERATION_RESERVE: u64 = 16;
/// Keep atomic metadata frames small enough to decode without a large
/// allocation and far below the `u32` frame-length ceiling.
pub(crate) const MAX_PUT_BATCH_PAYLOAD: usize = 1 << 20;
pub(crate) const MAX_PUT_BATCH_MUTATIONS: usize = 4096;

#[derive(Clone, Copy)]
struct JournalLimits {
    bytes: u64,
    records: u64,
    operations: u64,
    frame_payload: u64,
}

const RECOVERY_JOURNAL_LIMITS: JournalLimits = JournalLimits {
    bytes: MAX_JOURNAL_BYTES,
    records: MAX_JOURNAL_RECORDS,
    operations: MAX_JOURNAL_OPERATIONS,
    frame_payload: MAX_JOURNAL_FRAME_PAYLOAD,
};

const NORMAL_JOURNAL_LIMITS: JournalLimits = JournalLimits {
    bytes: MAX_JOURNAL_BYTES - RECOVERY_BYTE_RESERVE,
    records: MAX_JOURNAL_RECORDS - RECOVERY_RECORD_RESERVE,
    operations: MAX_JOURNAL_OPERATIONS - RECOVERY_OPERATION_RESERVE,
    frame_payload: MAX_JOURNAL_FRAME_PAYLOAD,
};

#[derive(Clone, Copy, Default)]
struct JournalUsage {
    bytes: u64,
    records: u64,
    operations: u64,
}

#[derive(Clone, Copy)]
enum LimitKind {
    Bytes,
    Records,
    Operations,
    FramePayload,
}

impl LimitKind {
    fn error(self, limits: JournalLimits) -> Error {
        let message = match self {
            Self::Bytes => format!("journal exceeds the {}-byte resource limit", limits.bytes),
            Self::Records => format!("journal exceeds the {}-record replay limit", limits.records),
            Self::Operations => format!(
                "journal exceeds the {}-operation replay limit",
                limits.operations
            ),
            Self::FramePayload => format!(
                "journal frame exceeds the {}-byte payload limit",
                limits.frame_payload
            ),
        };
        Error::Other(message)
    }
}

impl JournalUsage {
    fn add_record(
        self,
        frame_bytes: u64,
        operations: u64,
        limits: JournalLimits,
    ) -> std::result::Result<Self, LimitKind> {
        let bytes = self
            .bytes
            .checked_add(frame_bytes)
            .ok_or(LimitKind::Bytes)?;
        if bytes > limits.bytes {
            return Err(LimitKind::Bytes);
        }
        let records = self.records.checked_add(1).ok_or(LimitKind::Records)?;
        if records > limits.records {
            return Err(LimitKind::Records);
        }
        let operations = self
            .operations
            .checked_add(operations)
            .ok_or(LimitKind::Operations)?;
        if operations > limits.operations {
            return Err(LimitKind::Operations);
        }
        Ok(Self {
            bytes,
            records,
            operations,
        })
    }

    fn exceeded(self, limits: JournalLimits) -> Option<LimitKind> {
        if self.bytes > limits.bytes {
            Some(LimitKind::Bytes)
        } else if self.records > limits.records {
            Some(LimitKind::Records)
        } else if self.operations > limits.operations {
            Some(LimitKind::Operations)
        } else {
            None
        }
    }
}
trait JournalFile: Write + Send {
    fn sync_data(&self) -> io::Result<()>;
}
impl JournalFile for File {
    fn sync_data(&self) -> io::Result<()> {
        crate::store::sync_file_data(self)
    }
}
struct WriteFailure {
    kind: io::ErrorKind,
    message: String,
    /// End of the frame that was being flushed when the write failed.
    through: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ReplacementIdentity {
    len: u64,
    hash: [u8; 32],
}

struct PublicationFailure {
    kind: io::ErrorKind,
    message: String,
    intended: ReplacementIdentity,
}

impl PublicationFailure {
    fn new(error: &Error, intended: ReplacementIdentity) -> Self {
        match error {
            Error::Io(error) => Self {
                kind: error.kind(),
                message: error.to_string(),
                intended,
            },
            error => Self {
                kind: io::ErrorKind::Other,
                message: error.to_string(),
                intended,
            },
        }
    }

    fn error(&self) -> Error {
        io::Error::new(self.kind, self.message.clone()).into()
    }
}
impl WriteFailure {
    fn error(&self) -> Error {
        io::Error::new(self.kind, self.message.clone()).into()
    }
}

struct SyncFailure {
    kind: io::ErrorKind,
    message: String,
}

impl SyncFailure {
    fn new(error: &io::Error) -> Self {
        Self {
            kind: error.kind(),
            message: error.to_string(),
        }
    }

    fn error(&self) -> Error {
        io::Error::new(self.kind, self.message.clone()).into()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct JournalPut {
    pub local: bool,
    pub key: Vec<u8>,
    pub val: Option<Vec<u8>>,
}

impl JournalPut {
    fn validate(&self) -> Result<()> {
        validate_put(self.local, &self.key, self.val.as_deref())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PutBatchSize {
    mutations: usize,
    puts_payload: usize,
}

#[derive(Serialize)]
struct JournalPutRef<'a> {
    local: bool,
    key: &'a [u8],
    val: Option<&'a [u8]>,
}

impl PutBatchSize {
    pub(crate) fn new() -> Self {
        Self {
            mutations: 0,
            puts_payload: 0,
        }
    }

    pub(crate) fn push(&mut self, local: bool, key: &[u8], val: Option<&[u8]>) -> Result<()> {
        let mutations = self.mutations.checked_add(1).ok_or(Errno::TooBig)?;
        if mutations > MAX_PUT_BATCH_MUTATIONS {
            return Err(Errno::TooBig.into());
        }
        let put = JournalPutRef { local, key, val };
        let put_len = postcard::experimental::serialized_size(&put).map_err(Error::from)?;
        let puts_payload = self
            .puts_payload
            .checked_add(put_len)
            .ok_or(Errno::TooBig)?;
        let encoded_len = Self::encoded_len_for(mutations, puts_payload)?;
        if encoded_len > MAX_PUT_BATCH_PAYLOAD {
            return Err(Errno::TooBig.into());
        }
        self.mutations = mutations;
        self.puts_payload = puts_payload;
        Ok(())
    }

    pub(crate) fn mutations(self) -> usize {
        self.mutations
    }

    fn encoded_len_for(mutations: usize, puts_payload: usize) -> Result<usize> {
        // An empty batch supplies the enum discriminant and empty Vec prefix.
        // Replace that prefix with the prefix for the actual mutation count.
        let empty = postcard::experimental::serialized_size(&Rec::PutBatch { puts: Vec::new() })?;
        let empty_len = postcard::experimental::serialized_size(&0usize)?;
        let mutations_len = postcard::experimental::serialized_size(&mutations)?;
        empty
            .checked_sub(empty_len)
            .and_then(|n| n.checked_add(mutations_len))
            .and_then(|n| n.checked_add(puts_payload))
            .ok_or_else(|| Errno::TooBig.into())
    }

    fn from_puts(puts: &[JournalPut]) -> Result<Self> {
        let mut size = Self::new();
        for put in puts {
            size.push(put.local, &put.key, put.val.as_deref())?;
        }
        Ok(size)
    }
}

fn validate_put(local: bool, key: &[u8], val: Option<&[u8]>) -> Result<()> {
    key::validate(key)?;
    let ino = key::checked_ino(key)?;
    if !(crate::model::ROOT_INO..=crate::model::MAX_INO).contains(&ino) {
        return Err(Error::corrupt("metadata key has an invalid inode number"));
    }
    if let Some(val) = val {
        validate_entry(local, key, &Entry::decode(key, val)?)?;
    }
    Ok(())
}

/// Semantic checks on persisted entries that are also enforced by the live
/// mutation API. Keep these beside put admission so every journal writer and
/// replay path goes through the same constraints.
pub(crate) fn validate_entry(local: bool, key: &[u8], entry: &Entry) -> Result<()> {
    use crate::model::{
        BLOCK_LIST_MAX, BLOCK_SIZE, BlockRef, Data, INLINE_MAX, Kind, Layer, NAME_MAX, ROOT_INO,
        XATTR_VALUE_MAX,
    };

    fn validate_block_ref(block: &BlockRef) -> Result<()> {
        if block.len == 0 || u64::from(block.len) > BLOCK_SIZE {
            return Err(Error::corrupt("invalid block length"));
        }
        if let Some(hint) = block.hint
            && hint
                .offset
                .checked_add(u64::from(block.len) + crate::crypto::TAG_LEN as u64)
                .is_none()
        {
            return Err(Error::corrupt("block pack hint overflows"));
        }
        Ok(())
    }

    match entry {
        Entry::Inode(inode) => {
            let ino = key::checked_ino(key)?;
            let layer_matches_map = matches!(
                (local, &inode.layer),
                (true, Layer::Local) | (false, Layer::Shared | Layer::Platform(_))
            );
            if !layer_matches_map {
                return Err(Error::corrupt("inode layer does not match journal map"));
            }
            if inode.mode & !0o777 != 0 {
                return Err(Error::corrupt("invalid inode metadata"));
            }
            if inode.kind == Kind::File && inode.size > crate::volume::MAX_FILE_SIZE {
                return Err(Error::corrupt("file exceeds live size limit"));
            }
            match (&inode.kind, &inode.data) {
                (Kind::File, Data::Inline(data))
                    if data.len() > INLINE_MAX as usize || data.len() as u64 > inode.size =>
                {
                    return Err(Error::corrupt("oversized inline file data"));
                }
                (Kind::File, Data::Blocks(blocks)) => {
                    if blocks.len() > BLOCK_LIST_MAX
                        || blocks.len() as u64 > inode.size.div_ceil(BLOCK_SIZE)
                    {
                        return Err(Error::corrupt("oversized inline block list"));
                    }
                    for block in blocks.iter().flatten() {
                        validate_block_ref(block)?;
                    }
                }
                (Kind::Symlink, Data::Inline(target))
                    if target.is_empty()
                        || target.len() > crate::volume::SYMLINK_MAX
                        || target.len() as u64 != inode.size =>
                {
                    return Err(Error::corrupt("invalid symlink target"));
                }
                (Kind::Symlink, Data::Blocks(_) | Data::External) => {
                    return Err(Error::corrupt("symlink has block data"));
                }
                (Kind::Dir, Data::Inline(data)) if inode.size != 0 || !data.is_empty() => {
                    return Err(Error::corrupt("directory contains file data"));
                }
                (Kind::Dir, Data::Blocks(_) | Data::External) => {
                    return Err(Error::corrupt("directory has file data"));
                }
                (Kind::Fifo | Kind::Socket, _) => {
                    return Err(Error::corrupt("ephemeral inode was persisted"));
                }
                _ => {}
            }
            if ino == ROOT_INO {
                if inode.kind != Kind::Dir || inode.parent != 1 || !inode.name.is_empty() {
                    return Err(Error::corrupt("invalid root inode metadata"));
                }
            } else if inode.kind == Kind::Dir {
                if !(ROOT_INO..=crate::model::MAX_INO).contains(&inode.parent) {
                    return Err(Error::corrupt("directory has an invalid parent"));
                }
                crate::names::validate(&inode.name)
                    .map_err(|_| Error::corrupt("directory has an invalid name"))?;
            } else if inode.parent != 0 || !inode.name.is_empty() || inode.nlink == 0 {
                return Err(Error::corrupt("non-directory has invalid path metadata"));
            }
        }
        Entry::Dirent(dirent)
            if !(ROOT_INO..=crate::model::MAX_INO).contains(&dirent.ino)
                || key::ino(key) < ROOT_INO =>
        {
            return Err(Error::corrupt("invalid directory entry inode"));
        }
        Entry::Norm(canon) => {
            let name = key::rest(key);
            crate::names::validate(name).map_err(|_| Error::corrupt("invalid normalized name"))?;
            crate::names::validate(canon).map_err(|_| Error::corrupt("invalid canonical name"))?;
            if crate::names::nfc(canon).as_deref() != Some(name) {
                return Err(Error::corrupt(
                    "normalized name does not match canonical name",
                ));
            }
        }
        Entry::Xattr(value) if value.len() > XATTR_VALUE_MAX => {
            return Err(Error::corrupt("oversized xattr value"));
        }
        Entry::Block(block) => {
            if key::block_index(key) >= crate::volume::MAX_FILE_SIZE.div_ceil(BLOCK_SIZE) {
                return Err(Error::corrupt("block index exceeds live file size limit"));
            }
            validate_block_ref(block)?;
        }
        _ => {}
    }
    match key.first() {
        Some(&key::DIRENT) | Some(&key::NORM) => {
            crate::names::validate(key::rest(key))
                .map_err(|_| Error::corrupt("invalid directory name"))?;
        }
        Some(&key::XATTR) => {
            let name = key::rest(key);
            if name.is_empty() || name.len() > NAME_MAX {
                return Err(Error::corrupt("invalid xattr name"));
            }
        }
        _ => {}
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) enum Rec {
    Header {
        version: u32,
        org: Uuid,
        lineage: Uuid,
        branch: Uuid,
        base: Option<SnapshotId>,
        epoch: u64,
    },
    /// `local`: the local-layer map; otherwise the shared overlay, where
    /// `None` deletes from the base tree.
    Put {
        local: bool,
        key: Vec<u8>,
        val: Option<Vec<u8>>,
    },
    Dirty {
        ino: u64,
        idx: u64,
    },
    /// Blocks from `from` on no longer hold data (truncate, delete).
    Truncate {
        ino: u64,
        from: u64,
    },
    Sealed {
        snapshot: SnapshotId,
    },
    Epoch {
        epoch: u64,
    },
    /// A metadata change that replay must apply wholly or not at all. The
    /// enclosing journal frame has one checksum, so a torn tail cannot expose
    /// a partial multi-key operation such as `RENAME_EXCHANGE`.
    PutBatch {
        puts: Vec<JournalPut>,
    },
}

impl Rec {
    /// Applies the admission checks that do not depend on surrounding records.
    /// Both live appends and replay use this path so their accepted put/key
    /// shapes and atomic-batch limits cannot drift.
    fn validate_contents(&self) -> Result<()> {
        match self {
            Rec::Header { .. } | Rec::Sealed { .. } | Rec::Epoch { .. } => Ok(()),
            Rec::Dirty { ino, idx } => validate_data_position(*ino, *idx, false, "dirty block"),
            Rec::Truncate { ino, from } => {
                validate_data_position(*ino, *from, true, "dirty truncation")
            }
            Rec::Put { local, key, val } => validate_put(*local, key, val.as_deref()),
            Rec::PutBatch { puts } => {
                if puts.is_empty() {
                    return Err(Error::corrupt("empty journal put batch"));
                }
                PutBatchSize::from_puts(puts)?;
                puts.iter().try_for_each(JournalPut::validate)
            }
        }
    }
}

fn validate_data_position(ino: u64, block: u64, end: bool, what: &str) -> Result<()> {
    let max_blocks = crate::volume::MAX_FILE_SIZE.div_ceil(crate::model::BLOCK_SIZE);
    if !(crate::model::ROOT_INO..=crate::model::MAX_INO).contains(&ino)
        || block > max_blocks
        || (!end && block == max_blocks)
    {
        return Err(Error::corrupt(format!("invalid {what}")));
    }
    Ok(())
}

/// Validates a complete replay stream before any caller applies its records.
/// A normal journal has exactly one header and it is its first record.
pub(crate) fn validate_replay(recs: &[Rec]) -> Result<()> {
    validate_replay_records(recs, false)
}

fn validate_replay_records(recs: &[Rec], allow_rollback_guard: bool) -> Result<()> {
    if recs.is_empty() {
        return Err(Error::corrupt("empty journal"));
    }
    for (index, rec) in recs.iter().enumerate() {
        if index == 0 && !matches!(rec, Rec::Header { .. }) {
            return Err(Error::corrupt("journal record 0 is not a header"));
        }
        let rollback_guard = allow_rollback_guard
            && index == 1
            && recs.len() == 2
            && matches!(
                rec,
                Rec::Header {
                    version: LEGACY_VERSION,
                    base: Some(ROLLBACK_GUARD_SNAPSHOT),
                    epoch: u64::MAX,
                    ..
                }
            );
        if index != 0 && matches!(rec, Rec::Header { .. }) && !rollback_guard {
            return Err(Error::corrupt(format!(
                "journal record {index} is an unexpected header"
            )));
        }
        rec.validate_contents()
            .map_err(|error| Error::corrupt(format!("invalid journal record {index}: {error}")))?;
    }
    Ok(())
}

fn record_operations(record: &Rec) -> Result<u64> {
    match record {
        Rec::Header { .. } => Ok(0),
        Rec::PutBatch { puts } => u64::try_from(puts.len()).map_err(|_| Errno::TooBig.into()),
        _ => Ok(1),
    }
}

pub(crate) struct Journal {
    path: PathBuf,
    file: Box<dyn JournalFile>,
    buf: Vec<u8>,
    /// Prefix of `buf` whose corresponding live mutation has committed.
    committed: usize,
    written: usize,
    failed: Option<WriteFailure>,
    /// The first failed durability boundary. Mutations and rewrites remain
    /// fenced until an exact retry of `sync_data` succeeds.
    sync_failed: Option<SyncFailure>,
    /// A replacement reached the live pathname, but its directory entry was
    /// not proven durable. Mutations stay fenced until a retry proves that
    /// the pathname still names the exact staged replacement and syncs its
    /// parent directory.
    publication_failed: Option<PublicationFailure>,
    /// A total resource limit was reached after live state started changing.
    /// Keep the journal fenced so no prefix of that operation can be flushed.
    exhausted: Option<LimitKind>,
    usage: JournalUsage,
}

impl Journal {
    pub fn create(path: &Path, header: &Rec) -> Result<Self> {
        Self::replace(path, std::slice::from_ref(header))
    }

    fn replace<I>(path: &Path, recs: I) -> Result<Self>
    where
        I: IntoIterator,
        I::Item: Borrow<Rec>,
    {
        let (journal, tmp, _) = Self::stage_replacement(path, recs)?;
        if let Err(error) = crate::store::durable_rename(&tmp, path) {
            drop(journal);
            return Err(crate::store::discard_temporary(&tmp, error));
        }
        crate::store::sync_dir(path.parent().unwrap())?;
        Ok(journal)
    }

    fn stage_replacement<I>(path: &Path, recs: I) -> Result<(Self, PathBuf, ReplacementIdentity)>
    where
        I: IntoIterator,
        I::Item: Borrow<Rec>,
    {
        let tmp = Self::temporary_path(path);
        let mut journal = Self {
            path: path.to_owned(),
            file: Box::new(File::create(&tmp)?),
            buf: Vec::new(),
            committed: 0,
            written: 0,
            failed: None,
            sync_failed: None,
            publication_failed: None,
            exhausted: None,
            usage: JournalUsage::default(),
        };
        let staged = (|| {
            for rec in recs {
                journal.append(rec.borrow())?;
            }
            journal.sync()
        })();
        if let Err(error) = staged {
            drop(journal);
            return Err(crate::store::discard_temporary(&tmp, error));
        }
        let intended = match Self::replacement_identity(&tmp) {
            Ok(intended) => intended,
            Err(error) => {
                drop(journal);
                return Err(crate::store::discard_temporary(&tmp, error));
            }
        };
        Ok((journal, tmp, intended))
    }

    fn temporary_path(path: &Path) -> PathBuf {
        path.with_file_name(format!(
            "{}.tmp",
            path.file_name().unwrap().to_string_lossy()
        ))
    }

    fn replacement_identity(path: &Path) -> Result<ReplacementIdentity> {
        let mut file = File::open(path)?;
        Self::replacement_identity_file(&mut file)
    }

    fn replacement_identity_file(file: &mut File) -> Result<ReplacementIdentity> {
        let len = file.metadata()?.len();
        if len > RECOVERY_JOURNAL_LIMITS.bytes {
            return Err(Error::Other(format!(
                "staged journal exceeds the {}-byte identity limit",
                RECOVERY_JOURNAL_LIMITS.bytes
            )));
        }
        let mut hasher = blake3::Hasher::new();
        let mut buf = [0; 64 << 10];
        let mut read = 0u64;
        file.seek(SeekFrom::Start(0))?;
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            read = read
                .checked_add(u64::try_from(n).map_err(|_| Errno::TooBig)?)
                .ok_or(Errno::TooBig)?;
            if read > RECOVERY_JOURNAL_LIMITS.bytes {
                return Err(Error::Other(format!(
                    "staged journal exceeds the {}-byte identity limit",
                    RECOVERY_JOURNAL_LIMITS.bytes
                )));
            }
            hasher.update(&buf[..n]);
        }
        if read != len {
            return Err(Error::Other(
                "staged journal changed while its identity was computed".into(),
            ));
        }
        Ok(ReplacementIdentity {
            len,
            hash: *hasher.finalize().as_bytes(),
        })
    }

    fn prove_replacement(&self, intended: ReplacementIdentity) -> Result<File> {
        let mut file = OpenOptions::new()
            .read(true)
            .append(true)
            .open(&self.path)?;
        if file.metadata()?.len() != intended.len {
            return Err(Error::Other(
                "published journal no longer matches the intended replacement".into(),
            ));
        }
        crate::store::sync_file(&file)?;
        if Self::replacement_identity_file(&mut file)? != intended {
            return Err(Error::Other(
                "published journal no longer matches the intended replacement".into(),
            ));
        }
        crate::store::sync_dir(self.path.parent().unwrap())?;
        Ok(file)
    }

    fn retry_publication(&mut self) -> Result<()> {
        let Some(failure) = &self.publication_failed else {
            return Ok(());
        };
        let intended = failure.intended;
        match self.prove_replacement(intended) {
            Ok(file) => self.file = Box::new(file),
            Err(retry_error) => {
                tracing::warn!(
                    path = %self.path.display(),
                    original = %failure.error(),
                    retry = %retry_error,
                    "journal replacement remains fenced"
                );
                return Err(failure.error());
            }
        }
        self.publication_failed = None;
        Ok(())
    }

    fn publish_replacement<I>(&mut self, recs: I) -> Result<()>
    where
        I: IntoIterator,
        I::Item: Borrow<Rec>,
    {
        if let Some(failure) = &self.publication_failed {
            return Err(failure.error());
        }
        // A rewrite is the recovery path for a journal that reached its
        // normal ceiling. Preserve I/O fences, but do not reject the rewrite
        // merely because ordinary appends have exhausted their allowance.
        self.io_status()?;
        let (mut journal, tmp, intended) = Self::stage_replacement(&self.path, recs)?;
        if let Err(error) = crate::store::durable_rename(&tmp, &self.path) {
            drop(journal);
            return Err(crate::store::discard_temporary(&tmp, error));
        }
        match crate::store::sync_dir(self.path.parent().unwrap()) {
            Ok(()) => {
                *self = journal;
                Ok(())
            }
            Err(error) => {
                journal.publication_failed = Some(PublicationFailure::new(&error, intended));
                *self = journal;
                Err(error)
            }
        }
    }

    /// Reads every valid record and truncates only an incomplete final frame.
    pub fn open(path: &Path) -> Result<(Self, Vec<Rec>)> {
        Self::open_version(path, VERSION)
    }

    fn open_version(path: &Path, version: u32) -> Result<(Self, Vec<Rec>)> {
        Self::open_version_with_limits(path, version, RECOVERY_JOURNAL_LIMITS)
    }

    fn open_version_with_limits(
        path: &Path,
        version: u32,
        limits: JournalLimits,
    ) -> Result<(Self, Vec<Rec>)> {
        let file = File::open(path)?;
        let file_len = file.metadata()?.len();
        if file_len > limits.bytes {
            return Err(LimitKind::Bytes.error(limits));
        }
        let mut reader = BufReader::new(file);
        let mut recs = Vec::new();
        let mut usage = JournalUsage::default();
        loop {
            let at = usage.bytes;
            let mut frame_header = [0; 8];
            match reader.read(&mut frame_header[..1]) {
                Ok(0) => break,
                Ok(1) => {}
                Ok(_) => unreachable!(),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.into()),
            }
            if let Err(error) = reader.read_exact(&mut frame_header[1..]) {
                if error.kind() == io::ErrorKind::UnexpectedEof {
                    break;
                }
                return Err(error.into());
            }
            let len = u32::from_le_bytes(frame_header[..4].try_into().unwrap()) as u64;
            if len == 0 {
                return Err(Error::corrupt(format!(
                    "journal frame at byte {at} has an invalid length"
                )));
            }
            if len > limits.frame_payload {
                return Err(LimitKind::FramePayload.error(limits));
            }
            let frame_bytes = 8u64
                .checked_add(len)
                .ok_or_else(|| LimitKind::Bytes.error(limits))?;
            if usage
                .bytes
                .checked_add(frame_bytes)
                .is_none_or(|bytes| bytes > limits.bytes)
            {
                return Err(LimitKind::Bytes.error(limits));
            }
            let crc = u32::from_le_bytes(frame_header[4..].try_into().unwrap());
            let payload_len =
                usize::try_from(len).map_err(|_| LimitKind::FramePayload.error(limits))?;
            let mut payload = Vec::new();
            payload
                .try_reserve_exact(payload_len)
                .map_err(|_| Error::Other("cannot allocate bounded journal frame".into()))?;
            payload.resize(payload_len, 0);
            if let Err(error) = reader.read_exact(&mut payload) {
                if error.kind() == io::ErrorKind::UnexpectedEof {
                    break;
                }
                return Err(error.into());
            }
            if crc32fast::hash(&payload) != crc {
                return Err(Error::corrupt(format!(
                    "journal frame at byte {at} has a checksum mismatch"
                )));
            }
            let record: Rec = postcard::from_bytes(&payload).map_err(|error| {
                Error::corrupt(format!(
                    "journal frame at byte {at} has an invalid payload: {error}"
                ))
            })?;
            if let Rec::Header { version: found, .. } = &record
                && *found != version
            {
                return Err(Error::corrupt(format!(
                    "journal frame at byte {at} has version {found}, expected {version}"
                )));
            }
            let operations = record_operations(&record)?;
            usage = usage
                .add_record(frame_bytes, operations, limits)
                .map_err(|kind| kind.error(limits))?;
            recs.try_reserve(1)
                .map_err(|_| Error::Other("cannot allocate bounded journal replay".into()))?;
            recs.push(record);
        }
        match recs.first() {
            Some(Rec::Header { version: found, .. }) if *found == version => {}
            _ => return Err(Error::corrupt("journal header")),
        }
        validate_replay_records(
            &recs,
            version == LEGACY_VERSION && Self::has_rollback_guard(&recs),
        )?;
        if usage.bytes < file_len {
            tracing::warn!(path = %path.display(), dropped = file_len - usage.bytes, "journal had an incomplete final frame");
            let f = OpenOptions::new().write(true).open(path)?;
            f.set_len(usage.bytes)?;
            crate::store::sync_file(&f)?;
        }
        let file = OpenOptions::new().append(true).open(path)?;
        Ok((
            Self {
                path: path.to_owned(),
                file: Box::new(file),
                buf: Vec::new(),
                committed: 0,
                written: 0,
                failed: None,
                sync_failed: None,
                publication_failed: None,
                exhausted: None,
                usage,
            },
            recs,
        ))
    }

    /// Opens the current journal, migrating an old `journal` if necessary.
    /// Installing the guarded legacy pathname is the migration commit point.
    pub fn open_volume(dir: &Path, header: &Rec) -> Result<(Self, Vec<Rec>)> {
        let path = dir.join(JOURNAL);
        let legacy_path = dir.join(LEGACY_JOURNAL);
        let archive_path = dir.join(LEGACY_ARCHIVE);

        if legacy_path.exists() {
            let (_, legacy) = Self::open_version(&legacy_path, LEGACY_VERSION)?;
            if Self::has_rollback_guard(&legacy) {
                Self::prove_rollback_barrier(dir, &legacy, &archive_path)?;
                return Self::open(&path).map_err(|e| {
                    Error::Format(format!(
                        "DWFS journal v2 is required after migration; refusing rollback: {e}"
                    ))
                });
            }
            return Self::migrate(dir, &legacy);
        }

        if path.exists() {
            let (journal, recs) = Self::open(&path)?;
            Self::install_rollback_barrier(dir, &recs)?;
            return Ok((journal, recs));
        }

        let journal = Self::replace(&path, std::slice::from_ref(header))?;
        let recs = vec![header.clone()];
        Self::install_rollback_barrier(dir, &recs)?;
        Ok((journal, recs))
    }

    /// Reads the authoritative journal without changing its on-disk version.
    pub fn open_volume_read_only(dir: &Path) -> Result<Option<(Self, Vec<Rec>)>> {
        let legacy_path = dir.join(LEGACY_JOURNAL);
        let path = dir.join(JOURNAL);
        if legacy_path.exists() {
            let (_, legacy) = Self::open_version(&legacy_path, LEGACY_VERSION)?;
            if Self::has_rollback_guard(&legacy) {
                return Self::open(&path).map(Some).map_err(|e| {
                    Error::Format(format!(
                        "DWFS journal v2 is required after migration; refusing rollback: {e}"
                    ))
                });
            }
            return Self::open_version(&legacy_path, LEGACY_VERSION).map(Some);
        }
        if path.exists() {
            return Self::open(&path).map(Some);
        }
        Ok(None)
    }

    fn migrate(dir: &Path, legacy: &[Rec]) -> Result<(Self, Vec<Rec>)> {
        let recs = Self::with_header_version(legacy, VERSION)?;
        let journal = Self::replace(&dir.join(JOURNAL), &recs)?;
        Self::install_rollback_barrier(dir, &recs)?;
        Ok((journal, recs))
    }

    fn install_rollback_barrier(dir: &Path, current: &[Rec]) -> Result<()> {
        let legacy = Self::with_header_version(current, LEGACY_VERSION)?;
        Self::replace(&dir.join(LEGACY_ARCHIVE), &legacy)?;

        let header = legacy
            .first()
            .ok_or_else(|| Error::corrupt("empty journal"))?
            .clone();
        Self::install_rollback_tombstone(dir, &header)?;
        let guard = Self::rollback_guard(&header)?;
        Self::replace(&dir.join(LEGACY_JOURNAL), &[header, guard])?;
        Ok(())
    }

    /// Re-proves a barrier observed after restart. This covers a crash after
    /// the guard rename became visible but before its directory fsync finished.
    fn prove_rollback_barrier(dir: &Path, guarded: &[Rec], archive_path: &Path) -> Result<()> {
        Self::open_version(archive_path, LEGACY_VERSION).map_err(|error| {
            Error::Format(format!(
                "DWFS journal migration is incomplete: {} is unavailable: {error}",
                archive_path.display()
            ))
        })?;
        let header = guarded
            .first()
            .ok_or_else(|| Error::corrupt("empty guarded journal"))?;
        Self::install_rollback_tombstone(dir, header)?;
        crate::store::sync_dir(dir)?;
        Ok(())
    }

    fn install_rollback_tombstone(dir: &Path, header: &Rec) -> Result<()> {
        let Rec::Header { org, .. } = header else {
            return Err(Error::corrupt("journal header"));
        };
        let state_dir = dir
            .parent()
            .and_then(Path::parent)
            .ok_or_else(|| Error::corrupt("journal path"))?;
        let path = state_dir
            .join("orgs")
            .join(org.to_string())
            .join("snap")
            .join(ROLLBACK_GUARD_SNAPSHOT.to_string());
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                let written = file
                    .write_all(ROLLBACK_TOMBSTONE)
                    .map_err(Error::from)
                    .and_then(|()| crate::store::sync_file(&file));
                if let Err(error) = written {
                    drop(file);
                    return Err(Self::discard_incomplete_tombstone(&path, error));
                }
                crate::store::sync_dir(path.parent().unwrap())?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if fs::read(&path)? != ROLLBACK_TOMBSTONE {
                    return Err(Error::Format(format!(
                        "reserved DWFS rollback guard object already exists: {}",
                        path.display()
                    )));
                }
                // A prior attempt may have returned after this entry became
                // visible but before either fsync completed. Prove both again.
                crate::store::sync_file(&File::open(&path)?)?;
                crate::store::sync_dir(path.parent().unwrap())?;
            }
            Err(e) => return Err(e.into()),
        }
        Ok(())
    }

    fn discard_incomplete_tombstone(path: &Path, original: Error) -> Error {
        match fs::remove_file(path) {
            Ok(()) => original,
            Err(error) if error.kind() == io::ErrorKind::NotFound => original,
            Err(error) => Error::Other(format!(
                "{original}; removing incomplete rollback tombstone {} also failed: {error}",
                path.display()
            )),
        }
    }

    fn with_header_version(recs: &[Rec], version: u32) -> Result<Vec<Rec>> {
        let mut recs = recs.to_vec();
        match recs.first_mut() {
            Some(Rec::Header { version: found, .. }) => *found = version,
            _ => return Err(Error::corrupt("journal header")),
        }
        Ok(recs)
    }

    fn rollback_guard(header: &Rec) -> Result<Rec> {
        let Rec::Header {
            org,
            lineage,
            branch,
            ..
        } = header
        else {
            return Err(Error::corrupt("journal header"));
        };
        Ok(Rec::Header {
            version: LEGACY_VERSION,
            org: *org,
            lineage: *lineage,
            branch: *branch,
            base: Some(ROLLBACK_GUARD_SNAPSHOT),
            epoch: u64::MAX,
        })
    }

    fn has_rollback_guard(recs: &[Rec]) -> bool {
        matches!(
            recs.get(1),
            Some(Rec::Header {
                version: LEGACY_VERSION,
                base: Some(ROLLBACK_GUARD_SNAPSHOT),
                epoch: u64::MAX,
                ..
            })
        )
    }

    pub fn header(
        org: Uuid,
        lineage: Uuid,
        branch: Uuid,
        base: Option<SnapshotId>,
        epoch: u64,
    ) -> Rec {
        Rec::Header {
            version: VERSION,
            org,
            lineage,
            branch,
            base,
            epoch,
        }
    }

    pub fn append(&mut self, r: &Rec) -> Result<()> {
        self.append_pending(r)?;
        self.commit_pending()
    }

    /// Queues a record without making it eligible for publication.
    /// The caller must first commit the matching live mutation, then call
    /// [`Self::commit_pending`].
    pub fn append_pending(&mut self, r: &Rec) -> Result<()> {
        self.status()?;
        self.append_pending_with_limits(r, NORMAL_JOURNAL_LIMITS, true)
    }

    /// Queues a checkpoint commit from the capacity normal mutations cannot
    /// consume. Callers must compact immediately after committing it.
    pub(crate) fn append_recovery_pending(&mut self, r: &Rec) -> Result<()> {
        self.io_status()?;
        if let Some(kind) = self.exhausted {
            return Err(kind.error(NORMAL_JOURNAL_LIMITS));
        }
        self.append_pending_with_limits(r, RECOVERY_JOURNAL_LIMITS, false)
    }

    fn append_pending_with_limits(
        &mut self,
        r: &Rec,
        limits: JournalLimits,
        fence_on_limit: bool,
    ) -> Result<()> {
        r.validate_contents()?;
        let payload_len = postcard::experimental::serialized_size(r).map_err(Error::from)?;
        let payload_len = u64::try_from(payload_len).map_err(|_| Errno::TooBig)?;
        if payload_len > limits.frame_payload {
            if fence_on_limit {
                self.exhausted = Some(LimitKind::FramePayload);
            }
            return Err(LimitKind::FramePayload.error(limits));
        }
        let frame_bytes = 8u64.checked_add(payload_len).ok_or(Errno::TooBig)?;
        let operations = record_operations(r)?;
        let usage = match self.usage.add_record(frame_bytes, operations, limits) {
            Ok(usage) => usage,
            Err(kind) => {
                if fence_on_limit {
                    self.exhausted = Some(kind);
                }
                return Err(kind.error(limits));
            }
        };
        let payload = postcard::to_stdvec(r).expect("bounded journal records serialize");
        if payload.len() as u64 != payload_len {
            return Err(Error::Other(
                "journal record size changed during serialization".into(),
            ));
        }
        let payload_len = u32::try_from(payload.len()).map_err(|_| Errno::TooBig)?;
        self.buf.extend_from_slice(&payload_len.to_le_bytes());
        self.buf
            .extend_from_slice(&crc32fast::hash(&payload).to_le_bytes());
        self.buf.extend_from_slice(&payload);
        self.usage = usage;
        Ok(())
    }

    /// Marks every queued record as belonging to committed live state.
    ///
    /// Committed frames stay in the bounded in-memory buffer until
    /// [`Self::sync`]. Volume sync first makes the corresponding data files and
    /// their directory entries durable, so the journal cannot reach stable
    /// storage first through ordinary filesystem writeback.
    pub fn commit_pending(&mut self) -> Result<()> {
        if let Some(kind) = self.exhausted {
            return Err(kind.error(NORMAL_JOURNAL_LIMITS));
        }
        if let Some(kind) = self.usage.exceeded(NORMAL_JOURNAL_LIMITS) {
            return Err(kind.error(NORMAL_JOURNAL_LIMITS));
        }
        self.commit_pending_recovery()
    }

    pub(crate) fn commit_pending_recovery(&mut self) -> Result<()> {
        self.io_status()?;
        if let Some(kind) = self.exhausted {
            return Err(kind.error(NORMAL_JOURNAL_LIMITS));
        }
        self.committed = self.buf.len();
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        while self.written < self.committed {
            match self.file.write(&self.buf[self.written..self.committed]) {
                Ok(0) => {
                    let error = io::Error::new(
                        io::ErrorKind::WriteZero,
                        "failed to write the buffered journal frame",
                    );
                    self.remember_failure(&error);
                    return Err(error.into());
                }
                Ok(n) => {
                    self.written += n;
                    if self
                        .failed
                        .as_ref()
                        .is_some_and(|failure| self.written >= failure.through)
                    {
                        self.failed = None;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    self.remember_failure(&error);
                    return Err(error.into());
                }
            }
        }
        if self.committed != 0 {
            self.buf.drain(..self.committed);
            self.committed = 0;
            self.written = 0;
            self.failed = None;
        }
        Ok(())
    }

    fn remember_failure(&mut self, error: &io::Error) {
        if self.failed.is_none() {
            self.failed = Some(WriteFailure {
                kind: error.kind(),
                message: error.to_string(),
                through: self.committed,
            });
        }
    }

    pub fn status(&self) -> Result<()> {
        if let Some(failure) = &self.publication_failed {
            return Err(failure.error());
        }
        self.io_status()?;
        if let Some(kind) = self.exhausted {
            return Err(kind.error(NORMAL_JOURNAL_LIMITS));
        }
        if let Some(kind) = self.usage.exceeded(NORMAL_JOURNAL_LIMITS) {
            return Err(kind.error(NORMAL_JOURNAL_LIMITS));
        }
        Ok(())
    }

    fn io_status(&self) -> Result<()> {
        match &self.failed {
            Some(failure) => Err(failure.error()),
            None => match &self.sync_failed {
                Some(failure) => Err(failure.error()),
                None => Ok(()),
            },
        }
    }

    fn sync_file_data(&mut self) -> Result<()> {
        if self.sync_failed.is_some() {
            return match self.file.sync_data() {
                Ok(()) => {
                    self.sync_failed = None;
                    Ok(())
                }
                Err(_) => Err(self
                    .sync_failed
                    .as_ref()
                    .expect("the failed sync remains fenced")
                    .error()),
            };
        }
        if let Err(error) = self.file.sync_data() {
            self.sync_failed = Some(SyncFailure::new(&error));
            return Err(error.into());
        }
        Ok(())
    }

    pub fn sync(&mut self) -> Result<()> {
        self.retry_publication()?;
        if self.sync_failed.is_some() {
            return self.sync_file_data();
        }
        // A volume operation normally commits at its return boundary. If an
        // unrelated error interrupted it after individual live mutations,
        // their adjacent pending records still describe those exact changes.
        // An explicit sync is also a valid commit/retry boundary for them. Do
        // not call commit_pending here: a prior partial write must stay fenced
        // from new mutations while sync can still resume its unwritten suffix.
        if let Some(kind) = self.exhausted {
            return Err(kind.error(NORMAL_JOURNAL_LIMITS));
        }
        self.committed = self.buf.len();
        self.flush()?;
        self.sync_file_data()
    }

    /// Checks the journal before a checkpoint. A normal admission rejection
    /// may have left an incomplete logical operation in the buffer. Do not
    /// publish that prefix; the checkpoint will replace the journal from the
    /// complete live state instead.
    pub(crate) fn prepare_checkpoint(&mut self) -> Result<()> {
        self.retry_publication()?;
        if self.sync_failed.is_some() {
            return self.sync_file_data();
        }
        if self.exhausted.is_some() {
            return self.io_status();
        }
        if self.usage.exceeded(NORMAL_JOURNAL_LIMITS).is_some() {
            return self.sync_recovery();
        }
        self.sync()
    }

    pub(crate) fn sync_recovery(&mut self) -> Result<()> {
        self.retry_publication()?;
        if self.sync_failed.is_some() {
            return self.sync_file_data();
        }
        self.commit_pending_recovery()?;
        self.flush()?;
        self.sync_file_data()
    }

    pub(crate) fn rejected_normal_append(&self) -> bool {
        self.exhausted.is_some()
    }

    pub(crate) fn recovery_rewrite_needed(&self) -> bool {
        self.exhausted.is_some()
            || self.usage.bytes >= NORMAL_JOURNAL_LIMITS.bytes
            || self.usage.records >= NORMAL_JOURNAL_LIMITS.records
            || self.usage.operations >= NORMAL_JOURNAL_LIMITS.operations
    }

    pub fn len(&self) -> u64 {
        self.usage.bytes
    }

    /// Replaces the journal with `recs` (a header and a dump of live state).
    pub fn rewrite<I>(&mut self, recs: I) -> Result<()>
    where
        I: IntoIterator,
        I::Item: Borrow<Rec>,
    {
        self.publish_replacement(recs)
    }

    #[cfg(test)]
    pub(crate) fn fail_writes_after(&mut self, bytes: usize) -> FailControl {
        assert_eq!(self.written, 0);
        let control = FailControl::writes_after(bytes);
        self.file = Box::new(FailingFile {
            inner: OpenOptions::new().append(true).open(&self.path).unwrap(),
            control: control.clone(),
        });
        control
    }

    #[cfg(test)]
    pub(crate) fn fail_sync_data(&mut self) -> FailControl {
        assert!(self.sync_failed.is_none());
        let control = FailControl::sync_data();
        self.file = Box::new(FailingFile {
            inner: OpenOptions::new().append(true).open(&self.path).unwrap(),
            control: control.clone(),
        });
        control
    }

    #[cfg(test)]
    pub(crate) fn buffered_past_flush_threshold(&self) -> bool {
        self.committed > FLUSH_AT
    }

    #[cfg(test)]
    pub(crate) fn exhaust_bytes_on_next_append(&mut self) {
        assert!(self.exhausted.is_none());
        self.usage.bytes = NORMAL_JOURNAL_LIMITS.bytes;
    }
}

#[cfg(test)]
#[derive(Clone)]
pub(crate) struct FailControl {
    state: std::sync::Arc<FailState>,
}

#[cfg(test)]
struct FailState {
    remaining: std::sync::Mutex<usize>,
    writes_failing: std::sync::atomic::AtomicBool,
    sync_failing: std::sync::atomic::AtomicBool,
    sync_attempts: std::sync::atomic::AtomicUsize,
}

#[cfg(test)]
impl FailControl {
    fn writes_after(bytes: usize) -> Self {
        Self {
            state: std::sync::Arc::new(FailState {
                remaining: std::sync::Mutex::new(bytes),
                writes_failing: std::sync::atomic::AtomicBool::new(true),
                sync_failing: std::sync::atomic::AtomicBool::new(false),
                sync_attempts: std::sync::atomic::AtomicUsize::new(0),
            }),
        }
    }

    fn sync_data() -> Self {
        Self {
            state: std::sync::Arc::new(FailState {
                remaining: std::sync::Mutex::new(usize::MAX),
                writes_failing: std::sync::atomic::AtomicBool::new(false),
                sync_failing: std::sync::atomic::AtomicBool::new(true),
                sync_attempts: std::sync::atomic::AtomicUsize::new(0),
            }),
        }
    }

    pub(crate) fn recover(&self) {
        self.state
            .writes_failing
            .store(false, std::sync::atomic::Ordering::SeqCst);
        self.state
            .sync_failing
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }

    pub(crate) fn sync_attempts(&self) -> usize {
        self.state
            .sync_attempts
            .load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[cfg(test)]
struct FailingFile {
    inner: File,
    control: FailControl,
}

#[cfg(test)]
impl Write for FailingFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if !self
            .control
            .state
            .writes_failing
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return self.inner.write(buf);
        }
        let mut remaining = self.control.state.remaining.lock().unwrap();
        if *remaining == 0 {
            return Err(io::Error::other("injected journal write failure"));
        }
        let written = self.inner.write(&buf[..buf.len().min(*remaining)])?;
        *remaining -= written;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
impl JournalFile for FailingFile {
    fn sync_data(&self) -> io::Result<()> {
        let attempt = self
            .control
            .state
            .sync_attempts
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        if self
            .control
            .state
            .sync_failing
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(io::Error::other(format!(
                "injected journal sync failure on attempt {attempt}"
            )));
        }
        crate::store::sync_file_data(&self.inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{DurabilityFault, DurabilityOp};

    #[allow(dead_code)]
    #[derive(Debug, Deserialize)]
    enum OldRec {
        Header {
            version: u32,
            org: Uuid,
            lineage: Uuid,
            branch: Uuid,
            base: Option<SnapshotId>,
            epoch: u64,
        },
        Put {
            local: bool,
            key: Vec<u8>,
            val: Option<Vec<u8>>,
        },
        Dirty {
            ino: u64,
            idx: u64,
        },
        Truncate {
            ino: u64,
            from: u64,
        },
        Sealed {
            snapshot: SnapshotId,
        },
        Epoch {
            epoch: u64,
        },
    }

    fn volume_dir(root: &Path, org: Uuid, branch: Uuid) -> PathBuf {
        let dir = root.join("volumes").join(branch.to_string());
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(root.join("orgs").join(org.to_string()).join("snap")).unwrap();
        dir
    }

    fn old_decode(path: &Path) -> (Vec<OldRec>, usize) {
        let bytes = fs::read(path).unwrap();
        let mut recs = Vec::new();
        let mut at = 0;
        while bytes.len() - at >= 8 {
            let len = u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
            let crc = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap());
            let Some(payload) = bytes.get(at + 8..at + 8 + len) else {
                break;
            };
            if crc32fast::hash(payload) != crc {
                break;
            }
            let Ok(rec) = postcard::from_bytes(payload) else {
                break;
            };
            recs.push(rec);
            at += 8 + len;
        }
        (recs, at)
    }

    fn assert_guarded_for_old_reader(root: &Path, dir: &Path, org: Uuid) {
        let legacy = dir.join(LEGACY_JOURNAL);
        let legacy_len = fs::metadata(&legacy).unwrap().len() as usize;
        let (recs, decoded) = old_decode(&legacy);
        assert_eq!(decoded, legacy_len, "the old decoder must reach the guard");
        assert_eq!(recs.len(), 2);
        let OldRec::Header {
            version,
            org: guard_org,
            base,
            epoch,
            ..
        } = &recs[1]
        else {
            panic!("rollback guard is not an old-format header")
        };
        assert_eq!(*version, LEGACY_VERSION);
        assert_eq!(*guard_org, org);
        assert_eq!(*base, Some(ROLLBACK_GUARD_SNAPSHOT));
        assert_eq!(*epoch, u64::MAX);

        let tombstone = root
            .join("orgs")
            .join(org.to_string())
            .join("snap")
            .join(ROLLBACK_GUARD_SNAPSHOT.to_string());
        assert_eq!(fs::read(&tombstone).unwrap(), ROLLBACK_TOMBSTONE);
        assert!(crate::snapshot::SnapshotObject::parse(ROLLBACK_TOMBSTONE).is_err());
    }

    #[test]
    fn new_journal_installs_versioned_files_and_rollback_barrier() {
        let root = tempfile::tempdir().unwrap();
        let org = Uuid::new_v4();
        let branch = Uuid::new_v4();
        let dir = volume_dir(root.path(), org, branch);
        let header = Journal::header(org, Uuid::new_v4(), branch, None, 7);

        let (_, recs) = Journal::open_volume(&dir, &header).unwrap();

        assert_eq!(recs, [header]);
        assert!(dir.join(JOURNAL).is_file());
        assert!(dir.join(LEGACY_ARCHIVE).is_file());
        assert_guarded_for_old_reader(root.path(), &dir, org);
    }

    #[test]
    fn migrates_v1_with_a_put_batch_without_exposing_it_to_old_decoder() {
        let root = tempfile::tempdir().unwrap();
        let org = Uuid::new_v4();
        let branch = Uuid::new_v4();
        let dir = volume_dir(root.path(), org, branch);
        let header = Journal::header(org, Uuid::new_v4(), branch, None, 3);
        let mut old =
            Journal::with_header_version(std::slice::from_ref(&header), LEGACY_VERSION).unwrap();
        old.push(Rec::Put {
            local: false,
            key: key::xattr(1, b"before"),
            val: Some(b"exchange".to_vec()),
        });
        old.push(Rec::PutBatch {
            puts: vec![JournalPut {
                local: false,
                key: key::xattr(1, b"after"),
                val: Some(b"exchange".to_vec()),
            }],
        });
        Journal::replace(&dir.join(LEGACY_JOURNAL), &old).unwrap();

        let (_, migrated) = Journal::open_volume(&dir, &header).unwrap();

        assert_eq!(migrated.len(), 3);
        assert!(matches!(migrated.last(), Some(Rec::PutBatch { .. })));
        let (_, archive) =
            Journal::open_version(&dir.join(LEGACY_ARCHIVE), LEGACY_VERSION).unwrap();
        assert_eq!(archive.len(), 3, "the complete v1 journal is archived");
        assert_guarded_for_old_reader(root.path(), &dir, org);
    }

    #[test]
    fn migration_recovers_precommit_crash_states_and_restarts_after_commit() {
        let root = tempfile::tempdir().unwrap();
        let org = Uuid::new_v4();
        let lineage = Uuid::new_v4();
        let branch = Uuid::new_v4();
        let dir = volume_dir(root.path(), org, branch);
        let header = Journal::header(org, lineage, branch, None, 1);

        // Crash after journal.v2 was made but before any legacy path existed.
        Journal::replace(&dir.join(JOURNAL), std::slice::from_ref(&header)).unwrap();
        let (_, recs) = Journal::open_volume(&dir, &header).unwrap();
        assert_eq!(recs.as_slice(), std::slice::from_ref(&header));
        assert_guarded_for_old_reader(root.path(), &dir, org);

        // A pre-commit retry must prefer an unguarded legacy journal over
        // staged versioned files, including a leftover partial temp file.
        let mut old_header =
            Journal::with_header_version(std::slice::from_ref(&header), LEGACY_VERSION).unwrap();
        let old_header = old_header.remove(0);
        let authoritative = vec![old_header, Rec::Dirty { ino: 9, idx: 4 }];
        Journal::replace(&dir.join(LEGACY_JOURNAL), &authoritative).unwrap();
        fs::write(dir.join("journal.v2.tmp"), b"partial").unwrap();
        let (_, recs) = Journal::open_volume(&dir, &header).unwrap();
        assert_eq!(recs.last(), Some(&Rec::Dirty { ino: 9, idx: 4 }));

        // Once the guarded rename commits, restart uses journal.v2 and keeps
        // new-only records out of the rollback-visible legacy pathname.
        let (mut journal, _) = Journal::open_volume(&dir, &header).unwrap();
        journal
            .append(&Rec::PutBatch {
                puts: vec![JournalPut {
                    local: true,
                    key: key::xattr(1, b"restart"),
                    val: None,
                }],
            })
            .unwrap();
        journal.sync().unwrap();
        drop(journal);
        let (_, restarted) = Journal::open_volume(&dir, &header).unwrap();
        assert!(matches!(restarted.last(), Some(Rec::PutBatch { .. })));
        assert_guarded_for_old_reader(root.path(), &dir, org);
    }

    #[test]
    fn migration_fails_at_every_durability_boundary_and_recovers() {
        use DurabilityOp::{DirectorySync, FileSync, Rename};

        let expected = [
            FileSync,
            Rename,
            DirectorySync, // journal.v2
            FileSync,
            Rename,
            DirectorySync, // journal.v1
            FileSync,
            DirectorySync, // rollback tombstone
            FileSync,
            Rename,
            DirectorySync, // guarded journal
        ];

        for fail_at in 0..=expected.len() {
            let root = tempfile::tempdir().unwrap();
            let org = Uuid::new_v4();
            let branch = Uuid::new_v4();
            let dir = volume_dir(root.path(), org, branch);
            let header = Journal::header(org, Uuid::new_v4(), branch, None, 1);
            let mut legacy =
                Journal::with_header_version(std::slice::from_ref(&header), LEGACY_VERSION)
                    .unwrap();
            legacy.push(Rec::Dirty { ino: 41, idx: 9 });
            Journal::replace(&dir.join(LEGACY_JOURNAL), &legacy).unwrap();

            let fault = DurabilityFault::after(fail_at);
            let migrated = Journal::open_volume(&dir, &header);
            let operations = fault.operations();
            drop(fault);

            if fail_at < expected.len() {
                let error = migrated.err().expect("the selected boundary must fail");
                assert!(error.to_string().contains("injected"), "{error}");
                assert_eq!(operations, expected[..=fail_at]);
            } else {
                assert!(migrated.is_ok());
                assert_eq!(operations, expected);
            }

            assert!(
                fs::read_dir(&dir).unwrap().all(|entry| !entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".tmp")),
                "failed boundary {fail_at} left a journal temporary file"
            );

            // Restart must either repeat a precommit migration or re-prove a
            // visible post-rename guard before it reports success.
            let (_, restarted) = Journal::open_volume(&dir, &header).unwrap();
            assert_eq!(restarted.last(), Some(&Rec::Dirty { ino: 41, idx: 9 }));
            assert_guarded_for_old_reader(root.path(), &dir, org);
        }
    }

    #[test]
    fn guard_loss_is_repaired_but_archive_loss_stays_fail_closed() {
        let root = tempfile::tempdir().unwrap();
        let org = Uuid::new_v4();
        let branch = Uuid::new_v4();
        let dir = volume_dir(root.path(), org, branch);
        let header = Journal::header(org, Uuid::new_v4(), branch, None, 1);
        let (mut journal, _) = Journal::open_volume(&dir, &header).unwrap();
        journal.append(&Rec::Dirty { ino: 7, idx: 3 }).unwrap();
        journal.sync().unwrap();
        drop(journal);

        fs::remove_file(dir.join(LEGACY_JOURNAL)).unwrap();
        let (_, restarted) = Journal::open_volume(&dir, &header).unwrap();
        assert_eq!(restarted.last(), Some(&Rec::Dirty { ino: 7, idx: 3 }));
        assert_guarded_for_old_reader(root.path(), &dir, org);

        fs::remove_file(dir.join(LEGACY_ARCHIVE)).unwrap();
        let error = Journal::open_volume(&dir, &header)
            .err()
            .expect("a committed migration needs its rollback archive");
        assert!(matches!(error, Error::Format(_)));
        assert!(error.to_string().contains("journal.v1"));
    }

    #[test]
    fn repeated_postcommit_restarts_preserve_v2_and_block_old_readers() {
        let root = tempfile::tempdir().unwrap();
        let org = Uuid::new_v4();
        let branch = Uuid::new_v4();
        let dir = volume_dir(root.path(), org, branch);
        let header = Journal::header(org, Uuid::new_v4(), branch, None, 1);
        let (mut journal, _) = Journal::open_volume(&dir, &header).unwrap();
        let current = Rec::PutBatch {
            puts: vec![JournalPut {
                local: true,
                key: key::xattr(1, b"v2-only"),
                val: Some(b"current".to_vec()),
            }],
        };
        journal.append(&current).unwrap();
        journal.sync().unwrap();
        drop(journal);

        for _ in 0..3 {
            let (_, records) = Journal::open_volume(&dir, &header).unwrap();
            assert_eq!(records.last(), Some(&current));
            assert_guarded_for_old_reader(root.path(), &dir, org);
        }
    }

    #[test]
    fn postcommit_restart_reproves_every_barrier_sync() {
        use DurabilityOp::{DirectorySync, FileSync};

        let expected = [FileSync, DirectorySync, DirectorySync];
        for fail_at in 0..=expected.len() {
            let root = tempfile::tempdir().unwrap();
            let org = Uuid::new_v4();
            let branch = Uuid::new_v4();
            let dir = volume_dir(root.path(), org, branch);
            let header = Journal::header(org, Uuid::new_v4(), branch, None, 1);
            drop(Journal::open_volume(&dir, &header).unwrap());

            let fault = DurabilityFault::after(fail_at);
            let restarted = Journal::open_volume(&dir, &header);
            let operations = fault.operations();
            drop(fault);

            if fail_at < expected.len() {
                let error = restarted.err().expect("the selected boundary must fail");
                assert!(error.to_string().contains("injected"), "{error}");
                assert_eq!(operations, expected[..=fail_at]);
                drop(Journal::open_volume(&dir, &header).unwrap());
            } else {
                restarted.unwrap();
                assert_eq!(operations, expected);
            }
            assert_guarded_for_old_reader(root.path(), &dir, org);
        }
    }

    #[test]
    fn compaction_is_atomic_and_fences_an_unproven_publication() {
        use DurabilityOp::{DirectorySync, FileSync, Rename};

        let expected = [FileSync, Rename, DirectorySync];
        for fail_at in 0..=expected.len() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(JOURNAL);
            let header = Journal::header(Uuid::nil(), Uuid::nil(), Uuid::nil(), None, 1);
            let old = vec![header.clone(), Rec::Dirty { ino: 2, idx: 4 }];
            let compacted = vec![header.clone(), Rec::Epoch { epoch: 8 }];
            let mut journal = Journal::replace(&path, &old).unwrap();

            let fault = DurabilityFault::after(fail_at);
            let rewritten = journal.rewrite(&compacted);
            let operations = fault.operations();
            drop(fault);

            let first_error = if fail_at < expected.len() {
                let error = rewritten.expect_err("the selected boundary must fail");
                assert!(error.to_string().contains("injected"), "{error}");
                assert_eq!(operations, expected[..=fail_at]);
                Some(error.to_string())
            } else {
                rewritten.unwrap();
                assert_eq!(operations, expected);
                None
            };

            let tail = Rec::Dirty { ino: 99, idx: 1 };
            if fail_at == 2 {
                let first_error = first_error.as_ref().unwrap();
                assert_eq!(journal.status().unwrap_err().to_string(), *first_error);
                assert_eq!(
                    journal.append(&tail).unwrap_err().to_string(),
                    *first_error,
                    "a mutation must not cross the publication fence"
                );

                for retry_fail_at in [0, 1] {
                    let retry_fault = DurabilityFault::after(retry_fail_at);
                    assert_eq!(journal.sync().unwrap_err().to_string(), *first_error);
                    assert_eq!(
                        retry_fault.operations(),
                        [FileSync, DirectorySync][..=retry_fail_at]
                    );
                    drop(retry_fault);
                    assert_eq!(journal.status().unwrap_err().to_string(), *first_error);
                }

                let retry = DurabilityFault::after(usize::MAX);
                journal.sync().unwrap();
                assert_eq!(
                    retry.operations(),
                    [FileSync, DirectorySync, FileSync],
                    "retry must prove the exact file and its directory before normal sync"
                );
                drop(retry);
            }
            journal.append(&tail).unwrap();
            journal.sync().unwrap();
            drop(journal);

            let (_, records) = Journal::open(&path).unwrap();
            assert_eq!(records.last(), Some(&tail));
            if fail_at < 2 {
                assert_eq!(&records[..records.len() - 1], old);
            } else {
                assert_eq!(&records[..records.len() - 1], compacted);
            }
            assert!(!path.with_file_name("journal.v2.tmp").exists());
        }
    }

    #[test]
    fn publication_retry_refuses_a_different_complete_journal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(JOURNAL);
        let header = Journal::header(Uuid::nil(), Uuid::nil(), Uuid::nil(), None, 1);
        let old = vec![header.clone(), Rec::Dirty { ino: 2, idx: 4 }];
        let compacted = vec![header.clone(), Rec::Epoch { epoch: 8 }];
        let different = vec![header, Rec::Epoch { epoch: 9 }];
        let mut journal = Journal::replace(&path, &old).unwrap();

        let fault = DurabilityFault::after(2);
        let first_error = journal.rewrite(&compacted).unwrap_err().to_string();
        assert_eq!(
            fault.operations(),
            [
                DurabilityOp::FileSync,
                DurabilityOp::Rename,
                DurabilityOp::DirectorySync
            ]
        );
        drop(fault);

        let intended_len = fs::metadata(&path).unwrap().len();
        write_raw_records(&path, &different);
        assert_eq!(fs::metadata(&path).unwrap().len(), intended_len);
        let retry = DurabilityFault::after(usize::MAX);
        assert_eq!(journal.sync().unwrap_err().to_string(), first_error);
        assert_eq!(retry.operations(), [DurabilityOp::FileSync]);
        drop(retry);
        assert_eq!(journal.status().unwrap_err().to_string(), first_error);
        assert!(journal.append(&Rec::Epoch { epoch: 9 }).is_err());
        drop(journal);

        let (_, restarted) = Journal::open(&path).unwrap();
        assert_eq!(restarted, different);
    }

    #[test]
    fn restart_recovers_complete_old_or_new_journal_at_every_publication_boundary() {
        use DurabilityOp::{DirectorySync, FileSync};

        for fail_at in 0..=3 {
            let root = tempfile::tempdir().unwrap();
            let org = Uuid::new_v4();
            let branch = Uuid::new_v4();
            let dir = volume_dir(root.path(), org, branch);
            let header = Journal::header(org, Uuid::new_v4(), branch, None, 1);
            let old = vec![header.clone(), Rec::Dirty { ino: 2, idx: 4 }];
            let compacted = vec![header.clone(), Rec::Epoch { epoch: 8 }];
            let (mut journal, _) = Journal::open_volume(&dir, &header).unwrap();
            journal.append(&old[1]).unwrap();
            journal.sync().unwrap();

            let fault = DurabilityFault::after(fail_at);
            let rewritten = journal.rewrite(&compacted);
            drop(fault);
            if fail_at < 3 {
                rewritten.unwrap_err();
            } else {
                rewritten.unwrap();
            }
            drop(journal);

            let recovery = DurabilityFault::after(usize::MAX);
            let (_, restarted) = Journal::open_volume(&dir, &header).unwrap();
            assert_eq!(
                recovery.operations(),
                [FileSync, DirectorySync, DirectorySync]
            );
            drop(recovery);
            if fail_at < 2 {
                assert_eq!(restarted, old, "boundary {fail_at} selected new state");
            } else {
                assert_eq!(
                    restarted, compacted,
                    "boundary {fail_at} selected old state"
                );
            }
            assert!(!Journal::temporary_path(&dir.join(JOURNAL)).exists());
        }
    }

    #[test]
    fn committed_migration_refuses_missing_v2_instead_of_falling_back() {
        let root = tempfile::tempdir().unwrap();
        let org = Uuid::new_v4();
        let branch = Uuid::new_v4();
        let dir = volume_dir(root.path(), org, branch);
        let header = Journal::header(org, Uuid::new_v4(), branch, None, 1);
        drop(Journal::open_volume(&dir, &header).unwrap());
        fs::remove_file(dir.join(JOURNAL)).unwrap();

        let error = match Journal::open_volume(&dir, &header) {
            Ok(_) => panic!("missing journal.v2 was accepted"),
            Err(error) => error,
        };

        assert!(matches!(error, Error::Format(_)));
        assert!(error.to_string().contains("refusing rollback"));
        assert_guarded_for_old_reader(root.path(), &dir, org);
    }

    fn batch_with_encoded_len(target: usize) -> Rec {
        let encoded = |last_value_len| Rec::PutBatch {
            puts: (0..16)
                .map(|index| JournalPut {
                    local: false,
                    key: key::xattr(1, format!("sized-{index}").as_bytes()),
                    val: Some(vec![
                        0;
                        if index == 15 {
                            last_value_len
                        } else {
                            crate::model::XATTR_VALUE_MAX
                        }
                    ]),
                })
                .collect(),
        };
        let mut low = 0;
        let mut high = crate::model::XATTR_VALUE_MAX;
        while low <= high {
            let mid = low + (high - low) / 2;
            let record = encoded(mid);
            match postcard::to_stdvec(&record).unwrap().len().cmp(&target) {
                std::cmp::Ordering::Less => low = mid + 1,
                std::cmp::Ordering::Greater => high = mid - 1,
                std::cmp::Ordering::Equal => return record,
            }
        }
        panic!("no batch encodes to exactly {target} bytes");
    }

    fn raw_record_frame(record: &Rec) -> Vec<u8> {
        let payload = postcard::to_stdvec(record).unwrap();
        let mut frame = Vec::with_capacity(8 + payload.len());
        frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        frame.extend_from_slice(&crc32fast::hash(&payload).to_le_bytes());
        frame.extend_from_slice(&payload);
        frame
    }

    fn write_raw_records(path: &Path, records: &[Rec]) -> Vec<u8> {
        let bytes = records
            .iter()
            .flat_map(raw_record_frame)
            .collect::<Vec<_>>();
        fs::write(path, &bytes).unwrap();
        bytes
    }

    #[test]
    fn valid_current_and_legacy_replay_cover_every_record_and_key_variant() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.v2");
        let header = Journal::header(Uuid::nil(), Uuid::nil(), Uuid::nil(), None, 1);
        let records = vec![
            header.clone(),
            Rec::Put {
                local: false,
                key: key::inode(1),
                val: None,
            },
            Rec::Put {
                local: false,
                key: key::dirent(1, b"dirent"),
                val: None,
            },
            Rec::Put {
                local: false,
                key: key::norm(1, b"norm"),
                val: None,
            },
            Rec::Put {
                local: true,
                key: key::xattr(1, b"xattr"),
                val: Some(b"value".to_vec()),
            },
            Rec::Put {
                local: false,
                key: key::block(1, 0),
                val: None,
            },
            Rec::Dirty { ino: 1, idx: 0 },
            Rec::Truncate { ino: 1, from: 1 },
            Rec::Sealed {
                snapshot: SnapshotId([7; 32]),
            },
            Rec::Epoch { epoch: 2 },
            Rec::PutBatch {
                puts: vec![JournalPut {
                    local: false,
                    key: key::xattr(1, b"batch"),
                    val: Some(b"value".to_vec()),
                }],
            },
        ];

        Journal::replace(&path, &records).unwrap();
        let (_, current) = Journal::open(&path).unwrap();
        assert_eq!(current, records);

        let legacy_path = dir.path().join("journal.v1");
        let legacy = Journal::with_header_version(&records, LEGACY_VERSION).unwrap();
        Journal::replace(&legacy_path, &legacy).unwrap();
        let (_, reopened) = Journal::open_version(&legacy_path, LEGACY_VERSION).unwrap();
        assert_eq!(reopened, legacy);
    }

    fn test_inode(kind: crate::model::Kind, size: u64, data: crate::model::Data) -> Entry {
        Entry::Inode(Box::new(crate::model::Inode {
            kind,
            mode: 0o644,
            nlink: 1,
            size,
            mtime: 1,
            ctime: 1,
            btime: 1,
            generation: 1,
            layer: crate::model::Layer::Shared,
            parent: 0,
            name: Vec::new(),
            data,
        }))
    }

    fn put_entry(local: bool, key: Vec<u8>, entry: Entry) -> Rec {
        Rec::Put {
            local,
            key,
            val: Some(entry.encode()),
        }
    }

    #[test]
    fn semantic_admission_accepts_live_boundaries_for_append_and_replay() {
        use crate::crypto::BlockKey;
        use crate::ids::BlockId;
        use crate::model::{BLOCK_SIZE, BlockRef, Data, Dirent, Kind, XATTR_VALUE_MAX};

        let max_blocks = crate::volume::MAX_FILE_SIZE.div_ceil(BLOCK_SIZE);
        let max_name = vec![b'n'; crate::model::NAME_MAX];
        let records = vec![
            put_entry(
                false,
                key::inode(crate::model::MAX_INO),
                test_inode(Kind::File, 0, Data::Inline(Vec::new())),
            ),
            put_entry(
                false,
                key::inode(2),
                test_inode(Kind::File, crate::volume::MAX_FILE_SIZE, Data::External),
            ),
            put_entry(
                false,
                key::dirent(1, &max_name),
                Entry::Dirent(Dirent {
                    ino: 2,
                    kind: Kind::File,
                }),
            ),
            put_entry(
                false,
                key::norm(1, "é".as_bytes()),
                Entry::Norm("e\u{301}".as_bytes().to_vec()),
            ),
            put_entry(
                false,
                key::xattr(2, &max_name),
                Entry::Xattr(vec![0; XATTR_VALUE_MAX]),
            ),
            put_entry(
                false,
                key::block(2, max_blocks - 1),
                Entry::Block(BlockRef {
                    id: BlockId([1; 32]),
                    key: BlockKey([2; 32]),
                    len: BLOCK_SIZE as u32,
                    hint: None,
                }),
            ),
            put_entry(
                false,
                key::inode(3),
                test_inode(
                    Kind::Symlink,
                    crate::volume::SYMLINK_MAX as u64,
                    Data::Inline(vec![b't'; crate::volume::SYMLINK_MAX]),
                ),
            ),
            Rec::Dirty {
                ino: 2,
                idx: max_blocks - 1,
            },
            Rec::Truncate {
                ino: 2,
                from: max_blocks,
            },
        ];
        let header = Journal::header(Uuid::nil(), Uuid::nil(), Uuid::nil(), None, 1);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.v2");
        let mut journal = Journal::create(&path, &header).unwrap();
        for record in &records {
            record.validate_contents().unwrap();
            validate_replay(&[header.clone(), record.clone()]).unwrap();
            journal.append(record).unwrap();
        }
    }

    #[test]
    fn semantic_admission_rejects_validly_framed_invalid_shapes_and_limits() {
        use crate::crypto::BlockKey;
        use crate::ids::BlockId;
        use crate::model::{BLOCK_SIZE, BlockRef, Data, Kind, Layer, XATTR_VALUE_MAX};

        let max_blocks = crate::volume::MAX_FILE_SIZE.div_ceil(BLOCK_SIZE);
        let mut bad_mode = test_inode(Kind::File, 0, Data::Inline(Vec::new()));
        let Entry::Inode(inode) = &mut bad_mode else {
            unreachable!()
        };
        inode.mode = 0o1000;
        let mut ephemeral = test_inode(Kind::File, 0, Data::Inline(Vec::new()));
        let Entry::Inode(inode) = &mut ephemeral else {
            unreachable!()
        };
        inode.layer = Layer::Ephemeral;

        let invalid = vec![
            put_entry(
                false,
                key::inode(crate::model::EXHAUSTED_NEXT_INO),
                test_inode(Kind::File, 0, Data::Inline(Vec::new())),
            ),
            put_entry(
                false,
                key::inode(u64::MAX),
                test_inode(Kind::File, 0, Data::Inline(Vec::new())),
            ),
            put_entry(
                false,
                key::dirent(1, b"reserved-target"),
                Entry::Dirent(crate::model::Dirent {
                    ino: crate::model::EXHAUSTED_NEXT_INO,
                    kind: Kind::File,
                }),
            ),
            put_entry(false, key::inode(2), bad_mode),
            put_entry(false, key::inode(2), ephemeral),
            put_entry(
                false,
                key::inode(2),
                test_inode(Kind::File, crate::volume::MAX_FILE_SIZE + 1, Data::External),
            ),
            put_entry(
                false,
                key::inode(2),
                test_inode(
                    Kind::Symlink,
                    (crate::volume::SYMLINK_MAX + 1) as u64,
                    Data::Inline(vec![b't'; crate::volume::SYMLINK_MAX + 1]),
                ),
            ),
            put_entry(false, key::xattr(2, b""), Entry::Xattr(Vec::new())),
            put_entry(
                false,
                key::xattr(2, b"too-large"),
                Entry::Xattr(vec![0; XATTR_VALUE_MAX + 1]),
            ),
            put_entry(
                false,
                key::norm(1, "é".as_bytes()),
                Entry::Norm("ö".as_bytes().to_vec()),
            ),
            put_entry(
                false,
                key::block(2, max_blocks),
                Entry::Block(BlockRef {
                    id: BlockId([1; 32]),
                    key: BlockKey([2; 32]),
                    len: BLOCK_SIZE as u32,
                    hint: None,
                }),
            ),
            put_entry(
                false,
                key::block(2, 0),
                Entry::Block(BlockRef {
                    id: BlockId([1; 32]),
                    key: BlockKey([2; 32]),
                    len: 0,
                    hint: None,
                }),
            ),
            Rec::Dirty {
                ino: 2,
                idx: max_blocks,
            },
            Rec::Truncate {
                ino: 2,
                from: max_blocks + 1,
            },
            Rec::PutBatch { puts: Vec::new() },
        ];
        let header = Journal::header(Uuid::nil(), Uuid::nil(), Uuid::nil(), None, 1);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.v2");
        let mut journal = Journal::create(&path, &header).unwrap();
        for (case, record) in invalid.into_iter().enumerate() {
            let before = journal.len();
            assert!(record.validate_contents().is_err(), "case {case}");
            assert!(
                validate_replay(&[header.clone(), record.clone()]).is_err(),
                "case {case}"
            );
            assert!(journal.append(&record).is_err(), "case {case}");
            assert_eq!(journal.len(), before, "case {case}");

            let raw_path = dir.path().join(format!("invalid-{case}"));
            let raw = write_raw_records(&raw_path, &[header.clone(), record]);
            let error = Journal::open(&raw_path)
                .err()
                .expect("validly framed semantic violation was accepted");
            assert!(matches!(error, Error::Corrupt(_)), "case {case}: {error}");
            assert_eq!(fs::read(&raw_path).unwrap(), raw, "case {case}");
        }
    }

    #[test]
    fn malformed_keys_on_disk_return_corruption_without_panicking_or_rewriting() {
        let malformed = [
            Vec::new(),
            vec![key::INODE],
            key::dirents(1),
            key::norm(1, b""),
            key::xattrs(1),
            key::blocks(1),
            key::block(1, 0)[..16].to_vec(),
            key::inode(crate::model::EXHAUSTED_NEXT_INO),
            key::inode(u64::MAX),
            vec![b'?'; 9],
        ];

        for (case, key) in malformed.into_iter().enumerate() {
            for batched in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("journal.v2");
                let header = Journal::header(Uuid::nil(), Uuid::nil(), Uuid::nil(), None, 1);
                let put = JournalPut {
                    local: false,
                    key: key.clone(),
                    val: None,
                };
                let record = if batched {
                    Rec::PutBatch { puts: vec![put] }
                } else {
                    Rec::Put {
                        local: put.local,
                        key: put.key,
                        val: put.val,
                    }
                };
                let bytes = write_raw_records(&path, &[header, record]);

                let opened = std::panic::catch_unwind(|| Journal::open(&path));
                let error = opened
                    .expect("malformed key must not panic")
                    .err()
                    .expect("malformed key must fail replay");
                assert!(
                    matches!(error, Error::Corrupt(_)),
                    "case {case}, batched {batched}: {error}"
                );
                assert_eq!(
                    fs::read(&path).unwrap(),
                    bytes,
                    "case {case}, batched {batched}"
                );
            }
        }
    }

    #[test]
    fn admission_failure_before_a_torn_tail_preserves_the_whole_journal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.v2");
        let header = Journal::header(Uuid::nil(), Uuid::nil(), Uuid::nil(), None, 1);
        let invalid = Rec::Put {
            local: false,
            key: vec![key::INODE],
            val: None,
        };
        let mut bytes = write_raw_records(&path, &[header, invalid]);
        let mut torn = raw_record_frame(&Rec::Epoch { epoch: 2 });
        torn.truncate(torn.len() - 1);
        bytes.extend_from_slice(&torn);
        fs::write(&path, &bytes).unwrap();

        let error = Journal::open(&path)
            .err()
            .expect("invalid complete records must fail before tail repair");

        assert!(matches!(error, Error::Corrupt(_)), "{error}");
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }

    #[test]
    fn invalid_record_sequence_and_oversized_batch_fail_closed() {
        let header = Journal::header(Uuid::nil(), Uuid::nil(), Uuid::nil(), None, 1);
        let duplicate = [header.clone(), header.clone()];
        assert!(matches!(
            validate_replay(&duplicate),
            Err(Error::Corrupt(_))
        ));
        assert!(matches!(validate_replay(&[]), Err(Error::Corrupt(_))));
        assert!(matches!(
            validate_replay(&[Rec::Epoch { epoch: 2 }]),
            Err(Error::Corrupt(_))
        ));

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.v2");
        let puts = (0..=MAX_PUT_BATCH_MUTATIONS)
            .map(|_| JournalPut {
                local: false,
                key: key::xattr(1, b"over-limit"),
                val: None,
            })
            .collect();
        let bytes = write_raw_records(&path, &[header, Rec::PutBatch { puts }]);

        let opened = std::panic::catch_unwind(|| Journal::open(&path));
        let error = opened
            .expect("oversized batch must not panic")
            .err()
            .expect("oversized batch must fail replay");
        assert!(matches!(error, Error::Corrupt(_)), "{error}");
        assert!(error.to_string().contains("TooBig"), "{error}");
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }

    fn replay_limit_fixture(path: &Path) -> (Vec<Rec>, u64) {
        let records = vec![
            Journal::header(Uuid::nil(), Uuid::nil(), Uuid::nil(), None, 1),
            Rec::PutBatch {
                puts: vec![
                    JournalPut {
                        local: false,
                        key: key::xattr(1, b"a"),
                        val: None,
                    },
                    JournalPut {
                        local: true,
                        key: key::xattr(1, b"b"),
                        val: Some(b"value".to_vec()),
                    },
                ],
            },
            Rec::Epoch { epoch: 2 },
        ];
        let mut journal = Journal::replace(path, &records).unwrap();
        journal.sync().unwrap();
        drop(journal);
        let bytes = fs::metadata(path).unwrap().len();
        (records, bytes)
    }

    #[test]
    fn replay_accepts_exact_byte_record_and_operation_limits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let (expected, bytes) = replay_limit_fixture(&path);
        let limits = JournalLimits {
            bytes,
            records: 3,
            operations: 3,
            frame_payload: MAX_JOURNAL_FRAME_PAYLOAD,
        };

        let (journal, replayed) =
            Journal::open_version_with_limits(&path, VERSION, limits).unwrap();

        assert_eq!(replayed, expected);
        assert_eq!(journal.len(), bytes);
        assert_eq!(fs::metadata(&path).unwrap().len(), bytes);
    }

    #[test]
    fn restart_at_and_beyond_a_user_ceiling_remains_rewritable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let (records, bytes) = replay_limit_fixture(&path);
        let user_limits = JournalLimits {
            bytes,
            records: 3,
            operations: 3,
            frame_payload: MAX_JOURNAL_FRAME_PAYLOAD,
        };
        let recovery_limits = JournalLimits {
            bytes: bytes + 64,
            records: 4,
            operations: 4,
            frame_payload: MAX_JOURNAL_FRAME_PAYLOAD,
        };

        let (mut at_ceiling, replayed) =
            Journal::open_version_with_limits(&path, VERSION, recovery_limits).unwrap();
        assert_eq!(replayed, records);
        let tail = Rec::Epoch { epoch: 3 };
        let error = at_ceiling
            .append_pending_with_limits(&tail, user_limits, true)
            .unwrap_err();
        assert!(error.to_string().contains("resource limit"), "{error}");
        assert_eq!(fs::metadata(&path).unwrap().len(), bytes);
        drop(at_ceiling);

        let (mut beyond_ceiling, _) =
            Journal::open_version_with_limits(&path, VERSION, recovery_limits).unwrap();
        beyond_ceiling
            .append_pending_with_limits(&tail, recovery_limits, false)
            .unwrap();
        beyond_ceiling.commit_pending_recovery().unwrap();
        beyond_ceiling.sync_recovery().unwrap();
        drop(beyond_ceiling);
        assert!(Journal::open_version_with_limits(&path, VERSION, user_limits).is_err());

        let (mut recovered, replayed) =
            Journal::open_version_with_limits(&path, VERSION, recovery_limits).unwrap();
        assert_eq!(replayed.last(), Some(&tail));
        recovered
            .rewrite(std::slice::from_ref(&records[0]))
            .unwrap();
        drop(recovered);
        let (_, compacted) = Journal::open(&path).unwrap();
        assert_eq!(compacted, records[..1]);
    }

    fn put_with_frame_bytes(frame_bytes: u64) -> Option<Rec> {
        let payload_bytes = usize::try_from(frame_bytes.checked_sub(8)?).ok()?;
        let key = key::xattr(crate::model::ROOT_INO, b"capacity");
        let empty = Rec::Put {
            local: true,
            key: key.clone(),
            val: Some(Vec::new()),
        };
        let empty_bytes = postcard::experimental::serialized_size(&empty).ok()?;
        let estimate = payload_bytes.checked_sub(empty_bytes)?;
        let low = estimate.saturating_sub(16);
        let high = estimate.checked_add(16)?;
        (low..=high).find_map(|value_bytes| {
            let record = Rec::Put {
                local: true,
                key: key.clone(),
                val: Some(vec![b'x'; value_bytes]),
            };
            (postcard::experimental::serialized_size(&record).ok()? == payload_bytes)
                .then_some(record)
        })
    }

    #[test]
    fn production_byte_ceiling_restarts_and_compacts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let header = Journal::header(Uuid::nil(), Uuid::nil(), Uuid::nil(), None, 1);
        let mut journal = Journal::create(&path, &header).unwrap();
        let nominal_frame = 32 << 10;
        let nominal_record = put_with_frame_bytes(nominal_frame).unwrap();

        while NORMAL_JOURNAL_LIMITS.bytes - journal.len() > 2 * nominal_frame {
            journal.append(&nominal_record).unwrap();
        }
        let remaining = NORMAL_JOURNAL_LIMITS.bytes - journal.len();
        let (left, right) = (nominal_frame - 256..=nominal_frame + 256)
            .find_map(|left| {
                let right = remaining.checked_sub(left)?;
                put_with_frame_bytes(left)?;
                put_with_frame_bytes(right)?;
                Some((left, right))
            })
            .expect("the final two bounded frames must fill the byte ceiling exactly");
        journal
            .append(&put_with_frame_bytes(left).unwrap())
            .unwrap();
        journal
            .append(&put_with_frame_bytes(right).unwrap())
            .unwrap();
        journal.sync().unwrap();
        assert_eq!(journal.len(), NORMAL_JOURNAL_LIMITS.bytes);
        assert_eq!(
            fs::metadata(&path).unwrap().len(),
            NORMAL_JOURNAL_LIMITS.bytes
        );
        drop(journal);

        let (mut restarted, replayed) = Journal::open(&path).unwrap();
        assert_eq!(restarted.len(), NORMAL_JOURNAL_LIMITS.bytes);
        assert!(restarted.recovery_rewrite_needed());
        restarted
            .append_recovery_pending(&Rec::Sealed {
                snapshot: SnapshotId([8; 32]),
            })
            .unwrap();
        restarted.sync_recovery().unwrap();
        assert!(restarted.len() > NORMAL_JOURNAL_LIMITS.bytes);
        restarted
            .rewrite(std::slice::from_ref(&replayed[0]))
            .unwrap();
        drop(restarted);

        let (compacted, records) = Journal::open(&path).unwrap();
        assert_eq!(records, replayed[..1]);
        assert!(!compacted.recovery_rewrite_needed());
    }

    #[test]
    fn replay_rejects_excessive_record_and_operation_counts_without_truncating() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let (_, bytes) = replay_limit_fixture(&path);

        for (records, operations, message) in [
            (2, 3, "record replay limit"),
            (3, 2, "operation replay limit"),
        ] {
            let limits = JournalLimits {
                bytes,
                records,
                operations,
                frame_payload: MAX_JOURNAL_FRAME_PAYLOAD,
            };
            let error = match Journal::open_version_with_limits(&path, VERSION, limits) {
                Ok(_) => panic!("journal over the {message} was accepted"),
                Err(error) => error,
            };
            assert!(error.to_string().contains(message));
            assert_eq!(fs::metadata(&path).unwrap().len(), bytes);
        }
    }

    #[test]
    fn oversized_journal_bytes_are_rejected_without_reading_or_truncating() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let header = Journal::header(Uuid::nil(), Uuid::nil(), Uuid::nil(), None, 1);
        drop(Journal::create(&path, &header).unwrap());
        let oversized = MAX_JOURNAL_BYTES + 1;
        OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(oversized)
            .unwrap();

        let error = match Journal::open(&path) {
            Ok(_) => panic!("oversized journal was accepted"),
            Err(error) => error,
        };

        assert!(error.to_string().contains("byte resource limit"));
        assert_eq!(fs::metadata(&path).unwrap().len(), oversized);
    }

    #[test]
    fn append_accepts_the_byte_boundary_then_fences_further_growth() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let header = Journal::header(Uuid::nil(), Uuid::nil(), Uuid::nil(), None, 1);
        let mut journal = Journal::create(&path, &header).unwrap();
        let durable_len = fs::metadata(&path).unwrap().len();
        let record = Rec::Epoch { epoch: 2 };
        let frame_bytes =
            8 + u64::try_from(postcard::experimental::serialized_size(&record).unwrap()).unwrap();
        journal.usage.bytes = NORMAL_JOURNAL_LIMITS.bytes - frame_bytes;

        journal.append_pending(&record).unwrap();
        assert_eq!(journal.len(), NORMAL_JOURNAL_LIMITS.bytes);
        let buffered = journal.buf.len();

        let error = journal.append_pending(&record).unwrap_err();
        assert!(error.to_string().contains("byte resource limit"));
        assert_eq!(journal.buf.len(), buffered);
        assert!(journal.commit_pending().is_err());
        assert!(journal.status().is_err());
        assert_eq!(fs::metadata(&path).unwrap().len(), durable_len);
    }

    #[test]
    fn normal_admission_cannot_consume_the_recovery_reserve() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let header = Journal::header(Uuid::nil(), Uuid::nil(), Uuid::nil(), None, 1);
        let mut journal = Journal::create(&path, &header).unwrap();
        let normal = Rec::Epoch { epoch: 2 };
        let normal_frame =
            8 + u64::try_from(postcard::experimental::serialized_size(&normal).unwrap()).unwrap();
        journal.usage.bytes = NORMAL_JOURNAL_LIMITS.bytes - normal_frame;

        journal.append(&normal).unwrap();
        assert_eq!(journal.len(), NORMAL_JOURNAL_LIMITS.bytes);
        let sealed = Rec::Sealed {
            snapshot: SnapshotId([7; 32]),
        };
        journal.append_recovery_pending(&sealed).unwrap();
        assert!(journal.len() > NORMAL_JOURNAL_LIMITS.bytes);
        assert!(journal.len() <= RECOVERY_JOURNAL_LIMITS.bytes);
        journal.sync_recovery().unwrap();
        journal.prepare_checkpoint().unwrap();
        let before_rejection = journal.buf.len();
        let error = journal.append_pending(&normal).unwrap_err();
        assert!(error.to_string().contains("byte resource limit"), "{error}");
        assert_eq!(journal.buf.len(), before_rejection);
    }

    #[test]
    fn record_and_operation_reserves_are_maintenance_only() {
        let dir = tempfile::tempdir().unwrap();
        let header = Journal::header(Uuid::nil(), Uuid::nil(), Uuid::nil(), None, 1);
        let maintenance = Rec::Epoch { epoch: 2 };

        let mut at_record_ceiling = Journal::create(&dir.path().join("records"), &header).unwrap();
        at_record_ceiling.usage.records = NORMAL_JOURNAL_LIMITS.records;
        at_record_ceiling
            .append_recovery_pending(&maintenance)
            .unwrap();
        assert!(at_record_ceiling.usage.records <= RECOVERY_JOURNAL_LIMITS.records);
        assert!(at_record_ceiling.append_pending(&maintenance).is_err());

        let mut at_operation_ceiling =
            Journal::create(&dir.path().join("operations"), &header).unwrap();
        at_operation_ceiling.usage.operations = NORMAL_JOURNAL_LIMITS.operations;
        at_operation_ceiling
            .append_recovery_pending(&maintenance)
            .unwrap();
        assert!(at_operation_ceiling.usage.operations <= RECOVERY_JOURNAL_LIMITS.operations);
        assert!(at_operation_ceiling.append_pending(&maintenance).is_err());
    }

    #[test]
    fn put_batch_rewrite_expansion_fits_the_byte_reserve_bound() {
        let puts: Vec<_> = (0..MAX_PUT_BATCH_MUTATIONS)
            .map(|index| JournalPut {
                local: true,
                key: key::xattr(1, index.to_string().as_bytes()),
                val: Some(vec![b'x'; index % 17]),
            })
            .collect();
        let batch = Rec::PutBatch { puts: puts.clone() };
        let batch_bytes = 8 + postcard::experimental::serialized_size(&batch).unwrap();
        let rewritten_bytes: usize = puts
            .into_iter()
            .map(|put| {
                8 + postcard::experimental::serialized_size(&Rec::Put {
                    local: put.local,
                    key: put.key,
                    val: put.val,
                })
                .unwrap()
            })
            .sum();

        assert!(rewritten_bytes - batch_bytes <= 16 * MAX_PUT_BATCH_MUTATIONS);
    }

    fn encoded_frame(record: &Rec) -> Vec<u8> {
        encoded_payload_frame(&postcard::to_stdvec(record).unwrap())
    }

    fn encoded_payload_frame(payload: &[u8]) -> Vec<u8> {
        let mut frame = Vec::with_capacity(8 + payload.len());
        frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        frame.extend_from_slice(&crc32fast::hash(payload).to_le_bytes());
        frame.extend_from_slice(payload);
        frame
    }

    fn assert_corrupt_open_preserves(path: &Path, expected: &[u8]) -> Error {
        fs::write(path, expected).unwrap();
        let error = Journal::open(path)
            .err()
            .expect("the complete corrupt journal must be rejected");
        assert!(matches!(error, Error::Corrupt(_)), "{error}");
        assert_eq!(
            fs::read(path).unwrap(),
            expected,
            "failed open changed the corrupt journal"
        );
        error
    }

    #[test]
    fn complete_bad_crc_is_rejected_without_changing_the_journal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let header = Journal::header(Uuid::nil(), Uuid::nil(), Uuid::nil(), None, 1);
        let mut bytes = encoded_frame(&header);
        bytes.extend(encoded_frame(&Rec::Dirty { ino: 7, idx: 9 }));
        let corrupt_at = bytes.len();
        bytes.extend(encoded_frame(&Rec::Epoch { epoch: 2 }));
        bytes[corrupt_at + 4] ^= 0x80;

        let error = assert_corrupt_open_preserves(&path, &bytes);
        assert!(error.to_string().contains("checksum mismatch"), "{error}");
    }

    #[test]
    fn complete_bad_payload_is_rejected_without_changing_the_journal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let header = Journal::header(Uuid::nil(), Uuid::nil(), Uuid::nil(), None, 1);
        let mut bytes = encoded_frame(&header);
        let invalid_payload = [u8::MAX];
        assert!(postcard::from_bytes::<Rec>(&invalid_payload).is_err());
        bytes.extend(encoded_payload_frame(&invalid_payload));

        let error = assert_corrupt_open_preserves(&path, &bytes);
        assert!(error.to_string().contains("invalid payload"), "{error}");
    }

    #[test]
    fn corruption_before_a_valid_trailing_frame_cannot_commit_a_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let header = Journal::header(Uuid::nil(), Uuid::nil(), Uuid::nil(), None, 1);
        let prior = Rec::Epoch { epoch: 2 };
        let trailing = Rec::Epoch { epoch: 3 };
        let mut bytes = encoded_frame(&header);
        bytes.extend(encoded_frame(&prior));
        bytes.extend(encoded_payload_frame(&[u8::MAX]));
        bytes.extend(encoded_frame(&trailing));

        assert_corrupt_open_preserves(&path, &bytes);
        assert_corrupt_open_preserves(&path, &bytes);
    }

    #[test]
    fn complete_invalid_length_and_version_are_not_treated_as_torn_tails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let header = Journal::header(Uuid::nil(), Uuid::nil(), Uuid::nil(), None, 1);

        let mut invalid_length = encoded_frame(&header);
        invalid_length.extend_from_slice(&0u32.to_le_bytes());
        invalid_length.extend_from_slice(&crc32fast::hash(&[]).to_le_bytes());
        let error = assert_corrupt_open_preserves(&path, &invalid_length);
        assert!(error.to_string().contains("invalid length"), "{error}");

        let wrong_version = Rec::Header {
            version: VERSION + 1,
            org: Uuid::nil(),
            lineage: Uuid::nil(),
            branch: Uuid::nil(),
            base: None,
            epoch: 1,
        };
        let mut invalid_version = encoded_frame(&wrong_version);
        invalid_version.extend_from_slice(&[0xaa, 0xbb]);
        let error = assert_corrupt_open_preserves(&path, &invalid_version);
        assert!(error.to_string().contains("expected 2"), "{error}");
    }

    #[test]
    fn an_incomplete_final_frame_is_safely_truncated() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let header = Journal::header(Uuid::nil(), Uuid::nil(), Uuid::nil(), None, 1);
        let durable = Rec::Dirty { ino: 8, idx: 13 };
        let replacement = Rec::Epoch { epoch: 2 };
        let mut complete = encoded_frame(&header);
        complete.extend(encoded_frame(&durable));
        let mut torn = encoded_frame(&Rec::Epoch { epoch: 99 });
        torn.truncate(torn.len() - 3);
        let mut bytes = complete.clone();
        bytes.extend(torn);
        fs::write(&path, bytes).unwrap();

        let (mut journal, recs) = Journal::open(&path).unwrap();
        assert_eq!(recs, [header.clone(), durable.clone()]);
        assert_eq!(fs::read(&path).unwrap(), complete);
        journal.append(&replacement).unwrap();
        journal.sync().unwrap();
        drop(journal);

        let (_, recs) = Journal::open(&path).unwrap();
        assert_eq!(recs, [header, durable, replacement]);
    }

    #[test]
    fn a_torn_put_batch_replays_none_of_its_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let header = Journal::header(Uuid::nil(), Uuid::nil(), Uuid::nil(), None, 1);
        let mut journal = Journal::create(&path, &header).unwrap();
        journal
            .append(&Rec::PutBatch {
                puts: vec![
                    JournalPut {
                        local: false,
                        key: key::xattr(1, b"left"),
                        val: Some(b"right".to_vec()),
                    },
                    JournalPut {
                        local: false,
                        key: key::xattr(1, b"right"),
                        val: Some(b"left".to_vec()),
                    },
                ],
            })
            .unwrap();
        journal.sync().unwrap();
        drop(journal);

        let len = fs::metadata(&path).unwrap().len();
        let file = OpenOptions::new().write(true).open(&path).unwrap();
        file.set_len(len - 3).unwrap();
        let (_, records) = Journal::open(&path).unwrap();
        assert_eq!(records, [header]);
    }

    #[test]
    fn put_batch_limits_accept_the_boundaries_and_reject_the_next_byte_or_mutation() {
        let mut count_boundary = Vec::with_capacity(MAX_PUT_BATCH_MUTATIONS);
        for _ in 0..MAX_PUT_BATCH_MUTATIONS {
            count_boundary.push(JournalPut {
                local: false,
                key: key::xattr(1, b"counted"),
                val: None,
            });
        }
        PutBatchSize::from_puts(&count_boundary).unwrap();
        count_boundary.push(JournalPut {
            local: false,
            key: key::xattr(1, b"counted"),
            val: None,
        });
        assert!(matches!(
            PutBatchSize::from_puts(&count_boundary),
            Err(Error::Fs(Errno::TooBig))
        ));

        let boundary = batch_with_encoded_len(MAX_PUT_BATCH_PAYLOAD);
        let Rec::PutBatch { puts } = &boundary else {
            unreachable!();
        };
        PutBatchSize::from_puts(puts).unwrap();
        let mut oversized = puts.clone();
        oversized.last_mut().unwrap().val.as_mut().unwrap().push(0);
        assert!(matches!(
            PutBatchSize::from_puts(&oversized),
            Err(Error::Fs(Errno::TooBig))
        ));
    }

    #[test]
    fn rejected_batch_does_not_change_or_truncate_the_journal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let header = Journal::header(Uuid::nil(), Uuid::nil(), Uuid::nil(), None, 1);
        let mut journal = Journal::create(&path, &header).unwrap();
        let boundary = batch_with_encoded_len(MAX_PUT_BATCH_PAYLOAD);
        journal.append(&boundary).unwrap();
        let before_rejection = journal.len();

        let Rec::PutBatch { mut puts } = boundary.clone() else {
            unreachable!();
        };
        puts.last_mut().unwrap().val.as_mut().unwrap().push(0);
        assert!(matches!(
            journal.append(&Rec::PutBatch { puts }),
            Err(Error::Fs(Errno::TooBig))
        ));
        assert_eq!(journal.len(), before_rejection);

        journal.append(&Rec::Epoch { epoch: 2 }).unwrap();
        journal.sync().unwrap();
        let durable_len = fs::metadata(&path).unwrap().len();
        drop(journal);

        let (journal, records) = Journal::open(&path).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().len(), durable_len);
        assert_eq!(records, [header, boundary, Rec::Epoch { epoch: 2 }]);
        assert_eq!(journal.len(), durable_len);
    }

    #[test]
    fn sync_failure_fences_changes_and_preserves_the_first_error_until_retry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let header = Journal::header(Uuid::nil(), Uuid::nil(), Uuid::nil(), None, 1);
        let published = Rec::Dirty { ino: 7, idx: 11 };
        let rejected = Rec::Epoch { epoch: 2 };
        let mut journal = Journal::create(&path, &header).unwrap();
        let durable_len = fs::metadata(&path).unwrap().len();
        journal.append(&published).unwrap();
        let journal_len = journal.len();
        let control = journal.fail_sync_data();

        let first = journal.sync().unwrap_err();
        assert_eq!(
            first.to_string(),
            "injected journal sync failure on attempt 1"
        );
        assert_eq!(fs::metadata(&path).unwrap().len(), journal_len);
        assert!(journal_len > durable_len, "the frame must be written first");
        assert_eq!(journal.status().unwrap_err().to_string(), first.to_string());

        assert_eq!(
            journal.append(&rejected).unwrap_err().to_string(),
            first.to_string()
        );
        assert_eq!(journal.len(), journal_len);
        assert_eq!(
            journal
                .rewrite([header.clone(), rejected.clone()])
                .unwrap_err()
                .to_string(),
            first.to_string()
        );

        let repeated = journal.sync().unwrap_err();
        assert_eq!(repeated.to_string(), first.to_string());
        assert_eq!(control.sync_attempts(), 2);

        control.recover();
        journal.sync().unwrap();
        assert_eq!(control.sync_attempts(), 3);
        assert!(journal.status().is_ok());
        journal.append(&rejected).unwrap();
        journal.sync().unwrap();
        drop(journal);

        let (_, replayed) = Journal::open(&path).unwrap();
        assert_eq!(replayed, [header, published, rejected]);
    }

    #[test]
    fn recovery_sync_failure_at_normal_ceiling_is_sticky_until_retry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let header = Journal::header(Uuid::nil(), Uuid::nil(), Uuid::nil(), None, 1);
        let sealed = Rec::Sealed {
            snapshot: SnapshotId([9; 32]),
        };
        let mut journal = Journal::create(&path, &header).unwrap();
        journal.exhaust_bytes_on_next_append();
        journal.append_recovery_pending(&sealed).unwrap();
        let control = journal.fail_sync_data();

        let first = journal.sync_recovery().unwrap_err();
        assert_eq!(
            first.to_string(),
            "injected journal sync failure on attempt 1"
        );
        assert_eq!(journal.status().unwrap_err().to_string(), first.to_string());
        assert_eq!(
            journal
                .append_recovery_pending(&Rec::Epoch { epoch: 2 })
                .unwrap_err()
                .to_string(),
            first.to_string()
        );
        assert_eq!(
            journal
                .rewrite(std::slice::from_ref(&header))
                .unwrap_err()
                .to_string(),
            first.to_string()
        );

        assert_eq!(
            journal.sync_recovery().unwrap_err().to_string(),
            first.to_string()
        );
        assert_eq!(control.sync_attempts(), 2);
        control.recover();
        journal.sync_recovery().unwrap();
        assert_eq!(control.sync_attempts(), 3);
        assert!(
            journal
                .status()
                .unwrap_err()
                .to_string()
                .contains("resource limit")
        );

        journal.rewrite(std::slice::from_ref(&header)).unwrap();
        assert!(journal.status().is_ok());
        drop(journal);
        let (_, replayed) = Journal::open(&path).unwrap();
        assert_eq!(replayed, [header]);
    }

    #[test]
    fn retry_writes_only_the_unwritten_suffix_at_every_frame_boundary() {
        let records = [Rec::Dirty { ino: 7, idx: 11 }, Rec::Epoch { epoch: 2 }];
        for split in 0.. {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("journal");
            let header = Journal::header(Uuid::nil(), Uuid::nil(), Uuid::nil(), None, 1);
            let mut journal = Journal::create(&path, &header).unwrap();
            for record in &records {
                journal.append(record).unwrap();
            }
            if split == journal.buf.len() {
                break;
            }

            let control = journal.fail_writes_after(split);
            assert!(journal.sync().is_err(), "split at byte {split}");
            assert_eq!(journal.written, split, "split at byte {split}");
            assert!(journal.status().is_err(), "split at byte {split}");
            control.recover();
            journal.sync().unwrap();
            assert!(journal.status().is_ok(), "split at byte {split}");
            drop(journal);

            let (_, replayed) = Journal::open(&path).unwrap();
            assert_eq!(replayed, [vec![header], records.to_vec()].concat());
        }
    }

    #[test]
    fn sync_failure_is_sticky_until_the_frame_finishes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let header = Journal::header(Uuid::nil(), Uuid::nil(), Uuid::nil(), None, 1);
        let mut journal = Journal::create(&path, &header).unwrap();
        let durable_len = fs::metadata(&path).unwrap().len();
        let control = journal.fail_writes_after(8);
        let record = batch_with_encoded_len(MAX_PUT_BATCH_PAYLOAD);

        journal.append(&record).unwrap();
        assert!(journal.buffered_past_flush_threshold());
        assert_eq!(fs::metadata(&path).unwrap().len(), durable_len);
        assert!(journal.sync().is_err());
        assert_eq!(journal.written, 8);
        assert!(journal.status().is_err());
        control.recover();
        journal.sync().unwrap();
        drop(journal);

        let (_, replayed) = Journal::open(&path).unwrap();
        assert_eq!(replayed, [header, record]);
    }

    #[test]
    fn pending_frame_cannot_publish_before_sync() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let header = Journal::header(Uuid::nil(), Uuid::nil(), Uuid::nil(), None, 1);
        let mut journal = Journal::create(&path, &header).unwrap();
        let durable_len = fs::metadata(&path).unwrap().len();
        let control = journal.fail_writes_after(0);
        let record = Rec::Dirty { ino: 3, idx: 5 };

        journal.append_pending(&record).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().len(), durable_len);
        assert!(journal.status().is_ok());
        journal.commit_pending().unwrap();
        assert_eq!(fs::metadata(&path).unwrap().len(), durable_len);
        assert!(journal.sync().is_err());

        control.recover();
        journal.sync().unwrap();
        drop(journal);
        let (_, replayed) = Journal::open(&path).unwrap();
        assert_eq!(replayed, [header, record]);
    }
}
