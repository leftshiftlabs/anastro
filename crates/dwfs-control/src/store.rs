//! What DWFS needs from the workspaces store (§12): reads for the control
//! plane, deletes for GC (root credentials, `schedd` only), and lease-scoped
//! credentials for runners (§12.3). [`Bucket`] is any named store's client
//! (`anastro_objstore::Root::object_store`: R2, S3 or a directory) as an
//! [`ObjectStore`], and `anastro_objstore::Minter` is the [`Credentials`];
//! [`LocalStore`] and [`MemoryStore`] serve tests.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use anastro_api_types::dwfs::TempCredentials;
use anastro_objstore::object_store::{self, ObjectStoreExt, PutPayload, path::Path as ObjPath};
use anyhow::{Context, bail};
use async_trait::async_trait;
use bytes::Bytes;
use futures::TryStreamExt;
use time::OffsetDateTime;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectMeta {
    pub key: String,
    pub size: u64,
    pub last_modified: OffsetDateTime,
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
    /// Every object whose key starts with `prefix`, sorted by key.
    async fn list(&self, prefix: &str) -> anyhow::Result<Vec<ObjectMeta>>;
    async fn put(&self, key: &str, bytes: Bytes) -> anyhow::Result<()>;
    /// Deleting a missing object succeeds.
    async fn delete(&self, key: &str) -> anyhow::Result<()>;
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
    ObjectMeta {
        key: m.location.to_string(),
        size: m.size,
        last_modified: m
            .last_modified
            .timestamp_nanos_opt()
            .and_then(|n| OffsetDateTime::from_unix_timestamp_nanos(n.into()).ok())
            .unwrap_or(OffsetDateTime::UNIX_EPOCH),
    }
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

    async fn list(&self, prefix: &str) -> anyhow::Result<Vec<ObjectMeta>> {
        // Listing is by path segment: list the deepest directory the prefix
        // names, then filter.
        let dir = prefix.rfind('/').map(|i| ObjPath::from(&prefix[..i]));
        let mut out: Vec<ObjectMeta> = self
            .0
            .list(dir.as_ref())
            .map_ok(object_meta)
            .try_filter(|m| std::future::ready(m.key.starts_with(prefix)))
            .try_collect()
            .await
            .with_context(|| format!("listing {prefix}"))?;
        out.sort_by(|a, b| a.key.cmp(&b.key));
        Ok(out)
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

/// A directory (`provider = "local"`, §12.1): single-node clusters and tests.
#[derive(Debug, Clone)]
pub struct LocalStore {
    root: PathBuf,
}

impl LocalStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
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
    ObjectMeta {
        key,
        size: md.len(),
        last_modified: md
            .modified()
            .map(OffsetDateTime::from)
            .unwrap_or(OffsetDateTime::UNIX_EPOCH),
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

    async fn list(&self, prefix: &str) -> anyhow::Result<Vec<ObjectMeta>> {
        let root = self.root.clone();
        let prefix = prefix.to_owned();
        tokio::task::spawn_blocking(move || {
            // Walk from the deepest directory the prefix names.
            let dir = match prefix.rfind('/') {
                Some(i) => root.join(&prefix[..i]),
                None => root.clone(),
            };
            let mut out = Vec::new();
            let mut stack = vec![dir];
            while let Some(dir) = stack.pop() {
                let entries = match std::fs::read_dir(&dir) {
                    Ok(e) => e,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e).with_context(|| format!("listing {}", dir.display())),
                };
                for entry in entries {
                    let entry = entry?;
                    let md = entry.metadata()?;
                    let path = entry.path();
                    if md.is_dir() {
                        stack.push(path);
                        continue;
                    }
                    let Ok(rel) = path.strip_prefix(&root) else {
                        continue;
                    };
                    let key = rel.to_string_lossy().replace('\\', "/");
                    if key.starts_with(&prefix) && !key.ends_with(".tmp") {
                        out.push(meta(key, &md));
                    }
                }
            }
            out.sort_by(|a, b| a.key.cmp(&b.key));
            Ok(out)
        })
        .await?
    }

    async fn put(&self, key: &str, bytes: Bytes) -> anyhow::Result<()> {
        let path = self.path(key)?;
        tokio::task::spawn_blocking(move || {
            anastro_iroh_transport::write_atomic(&path, &bytes, 0o640)
                .with_context(|| format!("writing {}", path.display()))
        })
        .await?
    }

    async fn delete(&self, key: &str) -> anyhow::Result<()> {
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
        }))
    }

    async fn list(&self, prefix: &str) -> anyhow::Result<Vec<ObjectMeta>> {
        Ok(self
            .lock()
            .range(prefix.to_owned()..)
            .take_while(|(k, _)| k.starts_with(prefix))
            .map(|(k, (b, at))| ObjectMeta {
                key: k.clone(),
                size: b.len() as u64,
                last_modified: *at,
            })
            .collect())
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
        let keys: Vec<String> = store
            .list("o/a/")
            .await
            .unwrap()
            .into_iter()
            .map(|m| m.key)
            .collect();
        assert_eq!(keys, ["o/a/packs/p1", "o/a/snap/s1"]);
        assert_eq!(store.list("o/").await.unwrap().len(), 3);
        store.delete("o/a/packs/p1").await.unwrap();
        store.delete("o/a/packs/p1").await.unwrap();
        assert!(store.get("o/a/packs/p1").await.unwrap().is_none());
        assert!(store.get("../etc/passwd").await.is_err());
        assert!(store.get_limited("o/a/snap/s1", 0).await.is_err());
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn a_named_store() {
        let dir = std::env::temp_dir().join(format!("dwfs-bucket-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Bucket(Arc::new(
            object_store::local::LocalFileSystem::new_with_prefix(&dir).unwrap(),
        ));
        assert!(store.list("o/").await.unwrap().is_empty());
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
                let l = store.list(prefix).await.unwrap();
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
