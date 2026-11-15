//! What DWFS needs from the workspaces store (§12): reads for the control
//! plane, deletes for GC (root credentials, `schedd` only), and lease-scoped
//! credentials for runners (§12.3). [`Bucket`] is any named store's client
//! (`anastro_objstore::Root::object_store`: R2, S3 or a directory) as an
//! [`ObjectStore`], and `anastro_objstore::Minter` is the [`Credentials`];
//! [`LocalStore`] and [`MemoryStore`] serve tests.

use std::collections::{BTreeMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anastro_api_types::dwfs::TempCredentials;
use anastro_objstore::object_store::{self, ObjectStoreExt, PutPayload, path::Path as ObjPath};
use anyhow::{Context, bail};
use async_trait::async_trait;
use bytes::Bytes;
use futures::TryStreamExt;
use thiserror::Error;
use time::OffsetDateTime;
use tokio::time::Instant;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectMeta {
    pub key: String,
    pub size: u64,
    pub last_modified: OffsetDateTime,
    /// Metadata bytes retained or decoded for this entry. Callers enforce
    /// both per-object and aggregate limits before retaining the entry.
    pub metadata_bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectPage {
    pub objects: Vec<ObjectMeta>,
    pub continuation: Option<String>,
}

/// Hard limits for one discovery or reconciliation enumeration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnumerationBudget {
    pub page_size: usize,
    pub max_pages: usize,
    pub max_items: usize,
    pub max_metadata_bytes: usize,
    pub max_object_metadata_bytes: usize,
    pub max_key_bytes: usize,
    pub max_cursor_bytes: usize,
    pub max_elapsed: Duration,
}

impl Default for EnumerationBudget {
    fn default() -> Self {
        Self {
            page_size: 1_000,
            max_pages: 1_024,
            max_items: 100_000,
            max_metadata_bytes: 32 * 1024 * 1024,
            max_object_metadata_bytes: 8 * 1024,
            max_key_bytes: 1_024,
            max_cursor_bytes: 16 * 1024,
            max_elapsed: Duration::from_secs(5 * 60),
        }
    }
}

#[derive(Debug, Error)]
pub enum EnumerationError {
    #[error("object enumeration store request failed: {0}")]
    Store(#[source] anyhow::Error),
    #[error("object enumeration timed out after {limit:?}")]
    TimedOut { limit: Duration },
    #[error("object enumeration exceeded its {kind} budget of {limit}")]
    Budget { kind: &'static str, limit: usize },
    #[error("object enumeration returned {actual} entries in a page limited to {limit}")]
    OversizedPage { actual: usize, limit: usize },
    #[error("object enumeration metadata for {key:?} is {actual} bytes, limit {limit}")]
    OversizedMetadata {
        key: String,
        actual: usize,
        limit: usize,
    },
    #[error("object enumeration key is {actual} bytes, limit {limit}")]
    OversizedKey { actual: usize, limit: usize },
    #[error("object enumeration cursor is {actual} bytes, limit {limit}")]
    OversizedCursor { actual: usize, limit: usize },
    #[error("object enumeration returned key {key:?} outside prefix {prefix:?}")]
    OutsidePrefix { key: String, prefix: String },
    #[error("object enumeration did not advance after {previous:?}: {next:?}")]
    NonAdvancingCursor {
        previous: Option<String>,
        next: String,
    },
    #[error("object enumeration repeated continuation cursor {cursor:?}")]
    RepeatedCursor { cursor: String },
    #[error("object enumeration returned non-advancing or repeated key {key:?}")]
    NonAdvancingKey { key: String },
    #[error("object enumeration returned an empty page with continuation cursor {cursor:?}")]
    EmptyContinuedPage { cursor: String },
}

#[async_trait]
pub trait ObjectStore: Send + Sync {
    async fn get_limited(&self, key: &str, max: u64) -> anyhow::Result<Option<Bytes>>;
    async fn get(&self, key: &str) -> anyhow::Result<Option<Bytes>> {
        self.get_limited(key, u64::MAX).await
    }
    /// Bytes `start..end` of an object that exists.
    async fn get_range(&self, key: &str, start: u64, end: u64) -> anyhow::Result<Bytes>;
    async fn head(&self, key: &str) -> anyhow::Result<Option<ObjectMeta>>;
    /// At most `limit` objects whose keys start with `prefix`. A continuation
    /// is opaque and valid only with the same prefix.
    async fn list_page(
        &self,
        prefix: &str,
        continuation: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<ObjectPage>;
    async fn put(&self, key: &str, bytes: Bytes) -> anyhow::Result<()>;
    /// Deleting a missing object succeeds.
    async fn delete(&self, key: &str) -> anyhow::Result<()>;
}

/// Enumerate a prefix without allowing a backend to hide unbounded paging or
/// collection. Every limit is checked before retaining the next entry or
/// issuing the next request.
pub async fn list_bounded(
    store: &dyn ObjectStore,
    prefix: &str,
    budget: EnumerationBudget,
) -> Result<Vec<ObjectMeta>, EnumerationError> {
    for (kind, value) in [
        ("page size", budget.page_size),
        ("page/request", budget.max_pages),
        ("item", budget.max_items),
        ("metadata byte", budget.max_metadata_bytes),
        ("object metadata byte", budget.max_object_metadata_bytes),
        ("key byte", budget.max_key_bytes),
        ("cursor byte", budget.max_cursor_bytes),
    ] {
        if value == 0 {
            return Err(EnumerationError::Budget { kind, limit: value });
        }
    }

    let deadline = Instant::now() + budget.max_elapsed;
    let mut continuation: Option<String> = None;
    let mut seen_cursors = HashSet::new();
    let mut last_key: Option<String> = None;
    let mut metadata_bytes = 0usize;
    let mut pages = 0usize;
    let mut objects = Vec::new();

    loop {
        if pages == budget.max_pages {
            return Err(EnumerationError::Budget {
                kind: "page/request",
                limit: budget.max_pages,
            });
        }
        pages += 1;
        let page = tokio::time::timeout_at(
            deadline,
            store.list_page(prefix, continuation.as_deref(), budget.page_size),
        )
        .await
        .map_err(|_| EnumerationError::TimedOut {
            limit: budget.max_elapsed,
        })?
        .map_err(EnumerationError::Store)?;

        if page.objects.len() > budget.page_size {
            return Err(EnumerationError::OversizedPage {
                actual: page.objects.len(),
                limit: budget.page_size,
            });
        }
        let page_is_empty = page.objects.is_empty();
        for object in page.objects {
            if !object.key.starts_with(prefix) {
                return Err(EnumerationError::OutsidePrefix {
                    key: object.key,
                    prefix: prefix.to_owned(),
                });
            }
            if object.key.len() > budget.max_key_bytes {
                return Err(EnumerationError::OversizedKey {
                    actual: object.key.len(),
                    limit: budget.max_key_bytes,
                });
            }
            let object_metadata_bytes = object
                .metadata_bytes
                .max(object.key.len() + std::mem::size_of::<ObjectMeta>());
            if object_metadata_bytes > budget.max_object_metadata_bytes {
                return Err(EnumerationError::OversizedMetadata {
                    key: object.key,
                    actual: object_metadata_bytes,
                    limit: budget.max_object_metadata_bytes,
                });
            }
            if last_key.as_ref().is_some_and(|last| object.key <= *last) {
                return Err(EnumerationError::NonAdvancingKey { key: object.key });
            }
            if objects.len() == budget.max_items {
                return Err(EnumerationError::Budget {
                    kind: "item",
                    limit: budget.max_items,
                });
            }
            metadata_bytes = metadata_bytes.checked_add(object_metadata_bytes).ok_or(
                EnumerationError::Budget {
                    kind: "metadata byte",
                    limit: budget.max_metadata_bytes,
                },
            )?;
            if metadata_bytes > budget.max_metadata_bytes {
                return Err(EnumerationError::Budget {
                    kind: "metadata byte",
                    limit: budget.max_metadata_bytes,
                });
            }
            last_key = Some(object.key.clone());
            objects.push(object);
        }

        let Some(next) = page.continuation else {
            return Ok(objects);
        };
        if next.len() > budget.max_cursor_bytes {
            return Err(EnumerationError::OversizedCursor {
                actual: next.len(),
                limit: budget.max_cursor_bytes,
            });
        }
        metadata_bytes =
            metadata_bytes
                .checked_add(next.len())
                .ok_or(EnumerationError::Budget {
                    kind: "metadata byte",
                    limit: budget.max_metadata_bytes,
                })?;
        if metadata_bytes > budget.max_metadata_bytes {
            return Err(EnumerationError::Budget {
                kind: "metadata byte",
                limit: budget.max_metadata_bytes,
            });
        }
        if page_is_empty {
            return Err(EnumerationError::EmptyContinuedPage { cursor: next });
        }
        if continuation.as_ref() == Some(&next) {
            return Err(EnumerationError::NonAdvancingCursor {
                previous: continuation,
                next,
            });
        }
        if !seen_cursors.insert(next.clone()) {
            return Err(EnumerationError::RepeatedCursor { cursor: next });
        }
        continuation = Some(next);
    }
}

/// Mints what runners use to reach the store (§12.3): read-only credentials
/// scoped to `o/<org>/`, and a presigned PUT per object key.
#[async_trait]
pub trait Credentials: Send + Sync {
    async fn read_only(
        &self,
        org: Uuid,
        expires_at: OffsetDateTime,
    ) -> anyhow::Result<TempCredentials>;
    /// A PUT of one object (`o/<org>/packs/<id>` or `o/<org>/snap/<id>`)
    /// that can't overwrite, valid until `expires_at`.
    async fn presign_put(&self, key: &str, expires_at: OffsetDateTime)
    -> anyhow::Result<Presigned>;
}

/// A presigned PUT: send `headers` with it, they're signed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Presigned {
    pub url: String,
    pub headers: BTreeMap<String, String>,
}

#[async_trait]
impl Credentials for anastro_objstore::Minter {
    async fn read_only(
        &self,
        org: Uuid,
        expires_at: OffsetDateTime,
    ) -> anyhow::Result<TempCredentials> {
        Ok(self.mint(org, expires_at).await?.into())
    }

    async fn presign_put(
        &self,
        key: &str,
        expires_at: OffsetDateTime,
    ) -> anyhow::Result<Presigned> {
        let ttl = std::time::Duration::try_from(expires_at - OffsetDateTime::now_utc())
            .context("the URL would already have expired")?;
        let p = self.presign_object(key, ttl)?;
        Ok(Presigned {
            url: p.url,
            headers: p.headers,
        })
    }
}

/// A named store's client, keys relative to its prefix.
#[derive(Debug, Clone)]
pub struct Bucket(pub Arc<dyn object_store::ObjectStore>);

fn object_meta(m: object_store::ObjectMeta) -> ObjectMeta {
    let key = m.location.to_string();
    let metadata_bytes = key.len()
        + m.e_tag.as_ref().map_or(0, String::len)
        + m.version.as_ref().map_or(0, String::len)
        + std::mem::size_of::<ObjectMeta>();
    ObjectMeta {
        key,
        size: m.size,
        last_modified: m
            .last_modified
            .timestamp_nanos_opt()
            .and_then(|n| OffsetDateTime::from_unix_timestamp_nanos(n.into()).ok())
            .unwrap_or(OffsetDateTime::UNIX_EPOCH),
        metadata_bytes,
    }
}

impl Bucket {
    /// Use the store's native single-request ListObjectsV2 client when one is
    /// available. This is the production path for Garage, R2, and S3.
    pub fn from_root(root: &anastro_objstore::Root) -> anyhow::Result<Arc<dyn ObjectStore>> {
        let (objects, pages) = root.object_store_with_pages()?;
        let bucket = Self(objects);
        Ok(match pages {
            Some(pages) => Arc::new(PagedBucket { bucket, pages }),
            None => Arc::new(bucket),
        })
    }
}

#[derive(Debug, Clone)]
struct PagedBucket {
    bucket: Bucket,
    pages: anastro_objstore::PageStore,
}

#[async_trait]
impl ObjectStore for Bucket {
    async fn get_limited(&self, key: &str, max: u64) -> anyhow::Result<Option<Bytes>> {
        match self.0.get(&ObjPath::from(key)).await {
            Ok(r) => {
                anyhow::ensure!(
                    r.meta.size <= max,
                    "{key} Content-Length exceeds {max} bytes"
                );
                let expected = r.meta.size;
                let capacity =
                    usize::try_from(expected).context("object size is not representable")?;
                let mut bytes = Vec::with_capacity(capacity);
                let mut stream = r.into_stream();
                while let Some(chunk) = stream.try_next().await? {
                    let next = bytes
                        .len()
                        .checked_add(chunk.len())
                        .context("object size overflow")?;
                    anyhow::ensure!(next as u64 <= max, "{key} stream exceeds {max} bytes");
                    bytes.extend_from_slice(&chunk);
                }
                anyhow::ensure!(
                    bytes.len() as u64 == expected,
                    "{key} ended at the wrong length"
                );
                Ok(Some(bytes.into()))
            }
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {key}")),
        }
    }

    async fn get_range(&self, key: &str, start: u64, end: u64) -> anyhow::Result<Bytes> {
        self.0
            .get_range(&ObjPath::from(key), start..end)
            .await
            .with_context(|| format!("reading {key} {start}..{end}"))
    }

    async fn head(&self, key: &str) -> anyhow::Result<Option<ObjectMeta>> {
        match self.0.head(&ObjPath::from(key)).await {
            Ok(m) => Ok(Some(object_meta(m))),
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(e) => Err(e).with_context(|| format!("stat {key}")),
        }
    }

    async fn list_page(
        &self,
        prefix: &str,
        continuation: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<ObjectPage> {
        // Listing is by path segment: list the deepest directory the prefix
        // names, then filter.
        let dir = prefix.rfind('/').map(|i| ObjPath::from(&prefix[..i]));
        let mut stream = match continuation {
            Some(after) => self.0.list_with_offset(dir.as_ref(), &ObjPath::from(after)),
            None => self.0.list(dir.as_ref()),
        };
        let fetch = limit.saturating_add(1);
        let mut out = Vec::with_capacity(fetch);
        while out.len() < fetch {
            let Some(meta) = stream
                .try_next()
                .await
                .with_context(|| format!("listing {prefix}"))?
            else {
                break;
            };
            let meta = object_meta(meta);
            if meta.key.starts_with(prefix) {
                out.push(meta);
            }
        }
        out.sort_by(|a, b| a.key.cmp(&b.key));
        let has_more = out.len() > limit;
        out.truncate(limit);
        let continuation = has_more.then(|| {
            out.last()
                .expect("a continued page has an item")
                .key
                .clone()
        });
        Ok(ObjectPage {
            objects: out,
            continuation,
        })
    }

    async fn put(&self, key: &str, bytes: Bytes) -> anyhow::Result<()> {
        self.0
            .put(&ObjPath::from(key), PutPayload::from(bytes))
            .await
            .with_context(|| format!("writing {key}"))?;
        Ok(())
    }

    async fn delete(&self, key: &str) -> anyhow::Result<()> {
        match self.0.delete(&ObjPath::from(key)).await {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => Ok(()),
            Err(e) => Err(e).with_context(|| format!("deleting {key}")),
        }
    }
}

#[async_trait]
impl ObjectStore for PagedBucket {
    async fn get_limited(&self, key: &str, max: u64) -> anyhow::Result<Option<Bytes>> {
        self.bucket.get_limited(key, max).await
    }

    async fn get_range(&self, key: &str, start: u64, end: u64) -> anyhow::Result<Bytes> {
        self.bucket.get_range(key, start, end).await
    }

    async fn head(&self, key: &str) -> anyhow::Result<Option<ObjectMeta>> {
        self.bucket.head(key).await
    }

    async fn list_page(
        &self,
        prefix: &str,
        continuation: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<ObjectPage> {
        let page = self
            .pages
            .list_page(prefix, continuation.map(str::to_owned), limit)
            .await?;
        Ok(ObjectPage {
            objects: page.objects.into_iter().map(object_meta).collect(),
            continuation: page.continuation,
        })
    }

    async fn put(&self, key: &str, bytes: Bytes) -> anyhow::Result<()> {
        self.bucket.put(key, bytes).await
    }

    async fn delete(&self, key: &str) -> anyhow::Result<()> {
        self.bucket.delete(key).await
    }
}

/// A directory (`provider = "local"`, §12.1): single-node clusters and tests.
#[derive(Debug, Clone)]
pub struct LocalStore {
    root: PathBuf,
    read_only: bool,
}

impl LocalStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            read_only: false,
        }
    }

    pub fn with_read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    fn path(&self, key: &str) -> anyhow::Result<PathBuf> {
        let rel = Path::new(key);
        if key.is_empty()
            || key.ends_with('/')
            || !rel.components().all(|c| matches!(c, Component::Normal(_)))
        {
            bail!("invalid object key {key:?}");
        }
        Ok(self.root.join(rel))
    }
}

fn meta(key: String, md: &std::fs::Metadata) -> ObjectMeta {
    let metadata_bytes = key.len() + std::mem::size_of::<ObjectMeta>();
    ObjectMeta {
        key,
        size: md.len(),
        last_modified: md
            .modified()
            .map(OffsetDateTime::from)
            .unwrap_or(OffsetDateTime::UNIX_EPOCH),
        metadata_bytes,
    }
}

#[async_trait]
impl ObjectStore for LocalStore {
    async fn get_limited(&self, key: &str, max: u64) -> anyhow::Result<Option<Bytes>> {
        use tokio::io::AsyncReadExt;

        let path = self.path(key)?;
        let metadata = match tokio::fs::symlink_metadata(&path).await {
            Ok(metadata) if metadata.is_file() => metadata,
            Ok(_) => bail!("{key} is not a regular file"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("stating {key}")),
        };
        anyhow::ensure!(
            metadata.len() <= max,
            "{key} Content-Length exceeds {max} bytes"
        );
        let file = tokio::fs::File::open(path)
            .await
            .with_context(|| format!("opening {key}"))?;
        let mut bytes = Vec::with_capacity(
            usize::try_from(metadata.len()).context("object size is not representable")?,
        );
        file.take(max.saturating_add(1))
            .read_to_end(&mut bytes)
            .await?;
        anyhow::ensure!(
            bytes.len() as u64 <= max,
            "{key} stream exceeds {max} bytes"
        );
        anyhow::ensure!(
            bytes.len() as u64 == metadata.len(),
            "{key} changed while it was read"
        );
        Ok(Some(bytes.into()))
    }

    async fn get_range(&self, key: &str, start: u64, end: u64) -> anyhow::Result<Bytes> {
        use tokio::io::{AsyncReadExt, AsyncSeekExt};
        let mut f = tokio::fs::File::open(self.path(key)?)
            .await
            .with_context(|| format!("opening {key}"))?;
        f.seek(std::io::SeekFrom::Start(start)).await?;
        let mut buf = vec![0; end.saturating_sub(start) as usize];
        f.read_exact(&mut buf)
            .await
            .with_context(|| format!("reading {key} {start}..{end}"))?;
        Ok(buf.into())
    }

    async fn head(&self, key: &str) -> anyhow::Result<Option<ObjectMeta>> {
        match tokio::fs::metadata(self.path(key)?).await {
            Ok(md) if md.is_file() => Ok(Some(meta(key.to_owned(), &md))),
            Ok(_) => Ok(None),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("stat {key}")),
        }
    }

    async fn list_page(
        &self,
        prefix: &str,
        continuation: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<ObjectPage> {
        // Keep only the next page while walking. ReadDir handles form a
        // depth-first stack, so a directory with many children cannot grow a
        // path queue in memory. Async reads also let timeout or task
        // cancellation stop the walk without leaving a blocking worker.
        let dir = match prefix.rfind('/') {
            Some(i) => self.root.join(&prefix[..i]),
            None => self.root.clone(),
        };
        let first = match tokio::fs::read_dir(&dir).await {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(ObjectPage {
                    objects: Vec::new(),
                    continuation: None,
                });
            }
            Err(e) => return Err(e).with_context(|| format!("listing {}", dir.display())),
        };
        let mut stack = vec![first];
        let mut page = BTreeMap::new();
        while let Some(entries) = stack.last_mut() {
            let Some(entry) = entries.next_entry().await? else {
                stack.pop();
                continue;
            };
            let path = entry.path();
            let file_type = entry.file_type().await?;
            if file_type.is_dir() {
                stack.push(tokio::fs::read_dir(path).await?);
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            let Ok(rel) = path.strip_prefix(&self.root) else {
                continue;
            };
            let key = rel.to_string_lossy().replace('\\', "/");
            if !key.starts_with(prefix)
                || key.ends_with(".tmp")
                || continuation.is_some_and(|after| key.as_str() <= after)
            {
                continue;
            }
            let md = entry.metadata().await?;
            page.insert(key.clone(), meta(key, &md));
            if page.len() > limit.saturating_add(1) {
                page.pop_last();
            }
        }
        let mut objects: Vec<_> = page.into_values().collect();
        let has_more = objects.len() > limit;
        objects.truncate(limit);
        let continuation = has_more.then(|| {
            objects
                .last()
                .expect("a continued page has an item")
                .key
                .clone()
        });
        Ok(ObjectPage {
            objects,
            continuation,
        })
    }

    async fn put(&self, key: &str, bytes: Bytes) -> anyhow::Result<()> {
        anyhow::ensure!(!self.read_only, "the object store is read-only");
        let path = self.path(key)?;
        tokio::task::spawn_blocking(move || {
            anastro_iroh_transport::write_atomic(&path, &bytes, 0o640)
                .with_context(|| format!("writing {}", path.display()))
        })
        .await?
    }

    async fn delete(&self, key: &str) -> anyhow::Result<()> {
        anyhow::ensure!(!self.read_only, "the object store is read-only");
        match tokio::fs::remove_file(self.path(key)?).await {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e).with_context(|| format!("deleting {key}")),
        }
    }
}

/// An in-memory store with settable timestamps, for tests.
#[derive(Debug, Default)]
pub struct MemoryStore {
    objects: Mutex<BTreeMap<String, (Bytes, OffsetDateTime)>>,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Store `bytes` as if uploaded at `at`.
    pub fn insert_at(&self, key: &str, bytes: impl Into<Bytes>, at: OffsetDateTime) {
        self.lock().insert(key.to_owned(), (bytes.into(), at));
    }

    pub fn contains(&self, key: &str) -> bool {
        self.lock().contains_key(key)
    }

    pub fn keys(&self) -> Vec<String> {
        self.lock().keys().cloned().collect()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, (Bytes, OffsetDateTime)>> {
        self.objects.lock().expect("store lock")
    }
}

#[async_trait]
impl ObjectStore for MemoryStore {
    async fn get_limited(&self, key: &str, max: u64) -> anyhow::Result<Option<Bytes>> {
        self.lock()
            .get(key)
            .map(|(bytes, _)| {
                anyhow::ensure!(bytes.len() as u64 <= max, "{key} exceeds {max} bytes");
                Ok(bytes.clone())
            })
            .transpose()
    }

    async fn get_range(&self, key: &str, start: u64, end: u64) -> anyhow::Result<Bytes> {
        let objects = self.lock();
        let (b, _) = objects
            .get(key)
            .with_context(|| format!("no object {key}"))?;
        if start > end || end > b.len() as u64 {
            bail!("{key}: range {start}..{end} past {}", b.len());
        }
        Ok(b.slice(start as usize..end as usize))
    }

    async fn head(&self, key: &str) -> anyhow::Result<Option<ObjectMeta>> {
        Ok(self.lock().get(key).map(|(b, at)| ObjectMeta {
            key: key.to_owned(),
            size: b.len() as u64,
            last_modified: *at,
            metadata_bytes: key.len() + std::mem::size_of::<ObjectMeta>(),
        }))
    }

    async fn list_page(
        &self,
        prefix: &str,
        continuation: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<ObjectPage> {
        let start = continuation.unwrap_or(prefix);
        let mut objects: Vec<_> = self
            .lock()
            .range(start.to_owned()..)
            .filter(|(key, _)| continuation.is_none_or(|after| key.as_str() > after))
            .take_while(|(key, _)| key.starts_with(prefix))
            .take(limit.saturating_add(1))
            .map(|(key, (bytes, at))| ObjectMeta {
                key: key.clone(),
                size: bytes.len() as u64,
                last_modified: *at,
                metadata_bytes: key.len() + std::mem::size_of::<ObjectMeta>(),
            })
            .collect();
        let has_more = objects.len() > limit;
        objects.truncate(limit);
        let continuation = has_more.then(|| {
            objects
                .last()
                .expect("a continued page has an item")
                .key
                .clone()
        });
        Ok(ObjectPage {
            objects,
            continuation,
        })
    }

    async fn put(&self, key: &str, bytes: Bytes) -> anyhow::Result<()> {
        self.insert_at(key, bytes, OffsetDateTime::now_utc());
        Ok(())
    }

    async fn delete(&self, key: &str) -> anyhow::Result<()> {
        self.lock().remove(key);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, Ordering};

    use tokio::sync::Notify;

    async fn listed(store: &dyn ObjectStore, prefix: &str) -> Vec<ObjectMeta> {
        list_bounded(store, prefix, EnumerationBudget::default())
            .await
            .unwrap()
    }

    fn listed_meta(key: &str) -> ObjectMeta {
        ObjectMeta {
            key: key.to_owned(),
            size: 1,
            last_modified: OffsetDateTime::UNIX_EPOCH,
            metadata_bytes: key.len() + std::mem::size_of::<ObjectMeta>(),
        }
    }

    struct ScriptedStore {
        pages: Mutex<VecDeque<ObjectPage>>,
        calls: Mutex<Vec<(Option<String>, usize)>>,
        pending: bool,
        entered: Notify,
        dropped: Arc<AtomicBool>,
    }

    impl ScriptedStore {
        fn pages(pages: impl IntoIterator<Item = ObjectPage>) -> Self {
            Self {
                pages: Mutex::new(pages.into_iter().collect()),
                calls: Mutex::new(Vec::new()),
                pending: false,
                entered: Notify::new(),
                dropped: Arc::new(AtomicBool::new(false)),
            }
        }

        fn pending() -> Self {
            Self {
                pages: Mutex::new(VecDeque::new()),
                calls: Mutex::new(Vec::new()),
                pending: true,
                entered: Notify::new(),
                dropped: Arc::new(AtomicBool::new(false)),
            }
        }
    }

    struct DropFlag(Arc<AtomicBool>);

    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[async_trait]
    impl ObjectStore for ScriptedStore {
        async fn get_limited(&self, _key: &str, _max: u64) -> anyhow::Result<Option<Bytes>> {
            unreachable!()
        }

        async fn get_range(&self, _key: &str, _start: u64, _end: u64) -> anyhow::Result<Bytes> {
            unreachable!()
        }

        async fn head(&self, _key: &str) -> anyhow::Result<Option<ObjectMeta>> {
            unreachable!()
        }

        async fn list_page(
            &self,
            _prefix: &str,
            continuation: Option<&str>,
            limit: usize,
        ) -> anyhow::Result<ObjectPage> {
            self.calls
                .lock()
                .unwrap()
                .push((continuation.map(str::to_owned), limit));
            if self.pending {
                let _flag = DropFlag(self.dropped.clone());
                self.entered.notify_one();
                std::future::pending().await
            } else {
                self.pages
                    .lock()
                    .unwrap()
                    .pop_front()
                    .context("script exhausted")
            }
        }

        async fn put(&self, _key: &str, _bytes: Bytes) -> anyhow::Result<()> {
            unreachable!()
        }

        async fn delete(&self, _key: &str) -> anyhow::Result<()> {
            unreachable!()
        }
    }

    #[tokio::test]
    async fn bounded_enumeration_accepts_normal_multi_page_listing() {
        let store = ScriptedStore::pages([
            ObjectPage {
                objects: vec![listed_meta("o/a"), listed_meta("o/b")],
                continuation: Some("page-2".into()),
            },
            ObjectPage {
                objects: vec![listed_meta("o/c")],
                continuation: None,
            },
        ]);
        let budget = EnumerationBudget {
            page_size: 2,
            ..EnumerationBudget::default()
        };
        let keys: Vec<_> = list_bounded(&store, "o/", budget)
            .await
            .unwrap()
            .into_iter()
            .map(|object| object.key)
            .collect();
        assert_eq!(keys, ["o/a", "o/b", "o/c"]);
        assert_eq!(
            *store.calls.lock().unwrap(),
            [(None, 2), (Some("page-2".into()), 2)]
        );
    }

    #[tokio::test]
    async fn bounded_enumeration_rejects_hostile_pagination() {
        let store = ScriptedStore::pages([ObjectPage {
            objects: vec![listed_meta("o/a"), listed_meta("o/b")],
            continuation: None,
        }]);
        let error = list_bounded(
            &store,
            "o/",
            EnumerationBudget {
                page_size: 1,
                ..EnumerationBudget::default()
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(
            error,
            EnumerationError::OversizedPage {
                actual: 2,
                limit: 1
            }
        ));
    }

    #[tokio::test]
    async fn bounded_enumeration_rejects_non_advancing_cursor() {
        let store = ScriptedStore::pages([
            ObjectPage {
                objects: vec![listed_meta("o/a")],
                continuation: Some("same".into()),
            },
            ObjectPage {
                objects: vec![listed_meta("o/b")],
                continuation: Some("same".into()),
            },
        ]);
        let error = list_bounded(&store, "o/", EnumerationBudget::default())
            .await
            .unwrap_err();
        assert!(matches!(error, EnumerationError::NonAdvancingCursor { .. }));
    }

    #[tokio::test]
    async fn bounded_enumeration_rejects_repeated_page_with_new_cursor() {
        let store = ScriptedStore::pages([
            ObjectPage {
                objects: vec![listed_meta("o/a")],
                continuation: Some("first".into()),
            },
            ObjectPage {
                objects: vec![listed_meta("o/a")],
                continuation: Some("second".into()),
            },
        ]);
        let error = list_bounded(&store, "o/", EnumerationBudget::default())
            .await
            .unwrap_err();
        assert!(matches!(error, EnumerationError::NonAdvancingKey { .. }));
    }

    #[tokio::test]
    async fn bounded_enumeration_rejects_empty_continued_page() {
        let store = ScriptedStore::pages([ObjectPage {
            objects: Vec::new(),
            continuation: Some("unearned-next-page".into()),
        }]);
        let error = list_bounded(&store, "o/", EnumerationBudget::default())
            .await
            .unwrap_err();
        assert!(matches!(error, EnumerationError::EmptyContinuedPage { .. }));
        assert_eq!(store.calls.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn bounded_enumeration_rejects_oversized_metadata_before_retaining_it() {
        let mut object = listed_meta("o/a");
        object.metadata_bytes = 9_000;
        let store = ScriptedStore::pages([ObjectPage {
            objects: vec![object],
            continuation: None,
        }]);
        let error = list_bounded(&store, "o/", EnumerationBudget::default())
            .await
            .unwrap_err();
        assert!(matches!(error, EnumerationError::OversizedMetadata { .. }));
    }

    #[tokio::test]
    async fn bounded_enumeration_enforces_item_byte_and_request_budgets() {
        let two = || ObjectPage {
            objects: vec![listed_meta("o/a"), listed_meta("o/b")],
            continuation: None,
        };
        let item_error = list_bounded(
            &ScriptedStore::pages([two()]),
            "o/",
            EnumerationBudget {
                max_items: 1,
                ..EnumerationBudget::default()
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(
            item_error,
            EnumerationError::Budget { kind: "item", .. }
        ));

        let byte_error = list_bounded(
            &ScriptedStore::pages([ObjectPage {
                objects: vec![listed_meta("o/a")],
                continuation: None,
            }]),
            "o/",
            EnumerationBudget {
                max_metadata_bytes: 1,
                ..EnumerationBudget::default()
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(
            byte_error,
            EnumerationError::Budget {
                kind: "metadata byte",
                ..
            }
        ));

        let request_error = list_bounded(
            &ScriptedStore::pages([ObjectPage {
                objects: vec![listed_meta("o/a")],
                continuation: Some("more".into()),
            }]),
            "o/",
            EnumerationBudget {
                max_pages: 1,
                ..EnumerationBudget::default()
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(
            request_error,
            EnumerationError::Budget {
                kind: "page/request",
                ..
            }
        ));
    }

    #[tokio::test]
    async fn bounded_enumeration_timeout_cancels_the_page_request() {
        let store = ScriptedStore::pending();
        let dropped = store.dropped.clone();
        let error = list_bounded(
            &store,
            "o/",
            EnumerationBudget {
                max_elapsed: Duration::from_millis(10),
                ..EnumerationBudget::default()
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(error, EnumerationError::TimedOut { .. }));
        assert!(dropped.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn local_store() {
        let dir = std::env::temp_dir().join(format!("dwfs-store-{}", Uuid::new_v4()));
        let store = LocalStore::new(&dir);
        store
            .put("o/a/packs/p1", Bytes::from_static(b"hello"))
            .await
            .unwrap();
        store
            .put("o/a/snap/s1", Bytes::from_static(b"x"))
            .await
            .unwrap();
        store
            .put("o/b/packs/p2", Bytes::from_static(b"y"))
            .await
            .unwrap();
        assert_eq!(store.get("o/a/packs/p1").await.unwrap().unwrap(), "hello");
        assert_eq!(store.get_range("o/a/packs/p1", 1, 3).await.unwrap(), "el");
        assert_eq!(store.head("o/a/packs/p1").await.unwrap().unwrap().size, 5);
        let keys: Vec<String> = listed(&store, "o/a/")
            .await
            .into_iter()
            .map(|m| m.key)
            .collect();
        assert_eq!(keys, ["o/a/packs/p1", "o/a/snap/s1"]);
        assert_eq!(listed(&store, "o/").await.len(), 3);
        store.delete("o/a/packs/p1").await.unwrap();
        store.delete("o/a/packs/p1").await.unwrap();
        assert!(store.get("o/a/packs/p1").await.unwrap().is_none());
        assert!(store.get("../etc/passwd").await.is_err());
        assert!(store.get_limited("o/a/snap/s1", 0).await.is_err());
        let read_only = LocalStore::new(&dir).with_read_only(true);
        assert!(
            read_only
                .put("o/a/nope", Bytes::from_static(b"nope"))
                .await
                .is_err()
        );
        assert!(read_only.delete("o/a/snap/s1").await.is_err());
        assert!(read_only.get("o/a/snap/s1").await.unwrap().is_some());
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn a_named_store() {
        let dir = std::env::temp_dir().join(format!("dwfs-bucket-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Bucket(Arc::new(
            object_store::local::LocalFileSystem::new_with_prefix(&dir).unwrap(),
        ));
        assert!(listed(&store, "o/").await.is_empty());
        for key in ["o/a/packs/p1", "o/a/snap/s1", "o/ab/packs/p2"] {
            store.put(key, Bytes::from_static(b"hello")).await.unwrap();
        }
        assert_eq!(store.get("o/a/packs/p1").await.unwrap().unwrap(), "hello");
        assert!(store.get("o/a/packs/nope").await.unwrap().is_none());
        assert!(store.get_limited("o/a/snap/s1", 4).await.is_err());
        assert_eq!(
            store.get_limited("o/a/snap/s1", 5).await.unwrap().unwrap(),
            "hello"
        );
        assert_eq!(store.get_range("o/a/packs/p1", 1, 3).await.unwrap(), "el");
        let m = store.head("o/a/snap/s1").await.unwrap().unwrap();
        assert_eq!((m.key.as_str(), m.size), ("o/a/snap/s1", 5));
        assert!(m.last_modified > OffsetDateTime::now_utc() - time::Duration::minutes(1));
        let keys = |prefix: &'static str| {
            let store = store.clone();
            async move {
                let l = listed(&store, prefix).await;
                l.into_iter().map(|m| m.key).collect::<Vec<_>>()
            }
        };
        assert_eq!(keys("o/a/").await, ["o/a/packs/p1", "o/a/snap/s1"]);
        assert_eq!(keys("o/").await.len(), 3);
        assert!(keys("o/nope/").await.is_empty());
        store.delete("o/a/packs/p1").await.unwrap();
        store.delete("o/a/packs/p1").await.unwrap();
        assert!(store.head("o/a/packs/p1").await.unwrap().is_none());
        std::fs::remove_dir_all(dir).ok();
    }
}
