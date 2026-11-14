//! The workspaces store (§12): packs and snapshot objects under
//! `<prefix>/o/<org>/packs/<pack_id>` and `<prefix>/o/<org>/snap/<snapshot_id>`
//! (§12.2), through the `object_store` crate (a local directory, or any
//! S3-compatible store, R2 included).
//!
//! Runners read with lease-scoped temporary credentials and write only
//! through presigned PUT URLs (§12.3): [`Remote`] is the reader (and the
//! direct writer for tools holding root credentials, and tests);
//! [`PresignedSink`] writes through URLs from `dwfs/1` `PresignPuts`.

use std::future::Future;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use bytes::Bytes;
use futures::TryStreamExt;
use object_store::path::Path as ObjPath;
use object_store::{GetResult, ObjectStore, ObjectStoreExt};
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

use crate::error::{Error, Result};
use crate::ids::{EntryId, Location, PackId, SnapshotId};
use crate::limits::{PACK_WIRE_MAX, SNAPSHOT_WIRE_MAX};

/// An object the engine writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ObjectKey {
    Pack(PackId),
    Snapshot(SnapshotId),
}

impl ObjectKey {
    /// The key below the store's prefix: `o/<org>/packs/<id>` or
    /// `o/<org>/snap/<id>`.
    pub fn path(&self, org: Uuid) -> String {
        match self {
            ObjectKey::Pack(p) => format!("o/{org}/packs/{p}"),
            ObjectKey::Snapshot(s) => format!("o/{org}/snap/{s}"),
        }
    }
}

/// Runs `f` to completion from synchronous engine code. The engine's
/// filesystem API is synchronous (FUSE threads, or `spawn_blocking` from an
/// async frontend); this is where it waits for the network.
pub(crate) fn block_on<F: Future>(handle: &tokio::runtime::Handle, f: F) -> F::Output {
    match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(|| h.block_on(f))
        }
        _ => handle.block_on(f),
    }
}

/// S3-compatible store settings (§12.1 `s3` and `r2`).
#[derive(Clone, Default)]
pub struct S3Config {
    pub endpoint: Option<String>,
    pub region: String,
    pub bucket: String,
    pub prefix: String,
    pub path_style: bool,
    pub access_key_id: Option<String>,
    pub secret_access_key: Option<String>,
    pub session_token: Option<String>,
    /// Refreshing credentials (temp credentials renewed with the lease);
    /// overrides the static ones.
    pub credentials: Option<object_store::aws::AwsCredentialProvider>,
}

impl S3Config {
    /// R2's S3 endpoint for an account.
    pub fn r2(account_id: &str, bucket: &str, prefix: &str) -> Self {
        Self {
            endpoint: Some(format!("https://{account_id}.r2.cloudflarestorage.com")),
            region: "auto".into(),
            bucket: bucket.into(),
            prefix: prefix.into(),
            ..Default::default()
        }
    }
}

#[derive(Clone)]
pub struct Remote {
    store: Arc<dyn ObjectStore>,
    prefix: String,
    org: Uuid,
    handle: tokio::runtime::Handle,
    peers: Option<Arc<dyn PeerObjects>>,
    object_cache: Option<std::path::PathBuf>,
}

impl std::fmt::Debug for Remote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Remote({}, {:?})", self.store, self.prefix)
    }
}

impl Remote {
    pub fn new(
        store: Arc<dyn ObjectStore>,
        prefix: &str,
        org: Uuid,
        handle: tokio::runtime::Handle,
    ) -> Self {
        Self {
            store,
            prefix: prefix.trim_matches('/').to_owned(),
            org,
            handle,
            peers: None,
            object_cache: None,
        }
    }

    /// A `local` store (§12.1): a directory, single-node clusters only.
    pub fn local(dir: &std::path::Path, org: Uuid, handle: tokio::runtime::Handle) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let fs = object_store::local::LocalFileSystem::new_with_prefix(dir)?;
        Ok(Self::new(Arc::new(fs), "", org, handle))
    }

    pub fn s3(cfg: S3Config, org: Uuid, handle: tokio::runtime::Handle) -> Result<Self> {
        let mut b = object_store::aws::AmazonS3Builder::new()
            .with_region(&cfg.region)
            .with_bucket_name(&cfg.bucket)
            .with_virtual_hosted_style_request(!cfg.path_style);
        if let Some(e) = &cfg.endpoint {
            b = b.with_endpoint(e).with_allow_http(e.starts_with("http://"));
        }
        if let Some(c) = cfg.credentials {
            b = b.with_credentials(c);
        } else {
            if let Some(k) = cfg.access_key_id {
                b = b.with_access_key_id(k);
            }
            if let Some(s) = cfg.secret_access_key {
                b = b.with_secret_access_key(s);
            }
            if let Some(t) = cfg.session_token {
                b = b.with_token(t);
            }
        }
        Ok(Self::new(Arc::new(b.build()?), &cfg.prefix, org, handle))
    }

    pub fn org(&self) -> Uuid {
        self.org
    }

    pub fn handle(&self) -> &tokio::runtime::Handle {
        &self.handle
    }

    pub fn path(&self, key: &ObjectKey) -> ObjPath {
        let p = key.path(self.org);
        if self.prefix.is_empty() {
            ObjPath::from(p)
        } else {
            ObjPath::from(format!("{}/{p}", self.prefix))
        }
    }

    pub fn with_peers(mut self, peers: Arc<dyn PeerObjects>) -> Self {
        self.peers = Some(peers);
        self
    }

    pub async fn get_range(&self, key: &ObjectKey, range: Range<u64>) -> Result<Bytes> {
        let requested = range
            .end
            .checked_sub(range.start)
            .ok_or_else(|| Error::corrupt("invalid object range"))?;
        if requested > PACK_WIRE_MAX {
            return Err(Error::corrupt("object range exceeds limit"));
        }
        if self.peers.is_some() && matches!(key, ObjectKey::Pack(_)) {
            let bytes = self.get(key).await?;
            if range.start > range.end || range.end > bytes.len() as u64 {
                return Err(Error::corrupt("pack range exceeds verified bytes"));
            }
            return Ok(bytes.slice(range.start as usize..range.end as usize));
        }
        let bytes = self.store.get_range(&self.path(key), range).await?;
        if bytes.len() as u64 != requested {
            return Err(Error::corrupt("object range response has the wrong length"));
        }
        Ok(bytes)
    }

    pub fn with_object_cache(mut self, state: &std::path::Path) -> Self {
        self.object_cache = Some(state.join("orgs").join(self.org.to_string()));
        self
    }

    pub async fn get(&self, key: &ObjectKey) -> Result<Bytes> {
        let b = self.get_from_sources(key).await?;
        if let Some(root) = &self.object_cache {
            let file = root
                .join(match key {
                    ObjectKey::Pack(_) => "packs",
                    _ => "snap",
                })
                .join(match key {
                    ObjectKey::Pack(p) => p.to_string(),
                    ObjectKey::Snapshot(s) => s.to_string(),
                });
            let tmp = root.join("tmp");
            let bytes = b.clone();
            let object = *key;
            tokio::task::spawn_blocking(move || {
                crate::store::publish_verified_object(&tmp, &file, &object, &bytes)
            })
            .await
            .map_err(|e| Error::Other(e.to_string()))??;
        }
        Ok(b)
    }

    async fn get_from_sources(&self, key: &ObjectKey) -> Result<Bytes> {
        let limit = match key {
            ObjectKey::Pack(_) => PACK_WIRE_MAX,
            ObjectKey::Snapshot(_) => SNAPSHOT_WIRE_MAX,
        };
        let verified = |b: Bytes| -> Result<Bytes> {
            if b.len() as u64 > limit {
                return Err(Error::corrupt("remote object exceeds limit"));
            }
            verify_object(key, &b)?;
            Ok(b)
        };
        let staging_directory = self.staging_directory();
        let Some(peers) = &self.peers else {
            let result = self.store.get(&self.path(key)).await?;
            return verified(
                read_result_limited(result, limit, staging_directory.as_deref()).await?,
            );
        };
        // LAN first, store after the hedge delay, WAN only after the store reports NotFound.
        let lan = async { peers.get(*key, true).await.and_then(verified) };
        let store = async {
            match self.store.get(&self.path(key)).await {
                Ok(r) => {
                    verified(read_result_limited(r, limit, staging_directory.as_deref()).await?)
                }
                Err(object_store::Error::NotFound { .. }) => {
                    peers.get(*key, false).await.and_then(verified)
                }
                Err(e) => Err(e.into()),
            }
        };
        tokio::pin!(lan, store);
        tokio::select! {
            r=&mut lan=>match r {Ok(b)=>Ok(b),Err(_)=>store.await},
            _=tokio::time::sleep(peers.hedge_after())=>{
                tokio::select! {r=&mut lan=>match r{Ok(b)=>Ok(b),Err(_)=>store.await},r=&mut store=>match r{Ok(b)=>Ok(b),Err(_)=>lan.await}}
            }
        }
    }

    fn staging_directory(&self) -> Option<std::path::PathBuf> {
        self.object_cache.as_ref().map(|root| root.join("tmp"))
    }

    pub async fn exists(&self, key: &ObjectKey) -> Result<bool> {
        match self.store.head(&self.path(key)).await {
            Ok(_) => Ok(true),
            Err(object_store::Error::NotFound { .. }) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    pub async fn size(&self, key: &ObjectKey) -> Result<u64> {
        Ok(self.store.head(&self.path(key)).await?.size)
    }

    pub(crate) fn get_range_blocking(&self, key: &ObjectKey, range: Range<u64>) -> Result<Bytes> {
        block_on(&self.handle, self.get_range(key, range))
    }

    pub(crate) fn get_blocking(&self, key: &ObjectKey) -> Result<Bytes> {
        block_on(&self.handle, self.get(key))
    }
}

async fn read_result_limited(
    result: GetResult,
    limit: u64,
    staging_directory: Option<&Path>,
) -> Result<Bytes> {
    if result.meta.size > limit {
        return Err(Error::corrupt("remote Content-Length exceeds limit"));
    }
    let expected = result.meta.size;
    let capacity = usize::try_from(expected)
        .map_err(|_| Error::corrupt("remote Content-Length is not representable"))?;
    let staging = staging_directory
        .map(crate::store::IngestStaging::create)
        .transpose()?;
    let mut staged_writer = match &staging {
        Some(staging) => Some(tokio::fs::File::from_std(staging.writer()?)),
        None => None,
    };
    let mut bytes = Vec::with_capacity(if staging.is_some() { 0 } else { capacity });
    let mut received = 0usize;
    let mut stream = result.into_stream();
    while let Some(chunk) = stream.try_next().await? {
        let next = received
            .checked_add(chunk.len())
            .ok_or_else(|| Error::corrupt("remote object length overflows"))?;
        if next as u64 > limit {
            return Err(Error::corrupt("remote object stream exceeds limit"));
        }
        if let Some(writer) = &mut staged_writer {
            writer.write_all(&chunk).await?;
        } else {
            bytes.extend_from_slice(&chunk);
        }
        received = next;
    }
    if received as u64 != expected {
        return Err(Error::corrupt("remote object ended at the wrong length"));
    }
    if let Some(writer) = staged_writer {
        writer.sync_all().await?;
        drop(writer);
        bytes = staging
            .as_ref()
            .expect("staged writer has a staging file")
            .read(limit)?;
    }
    Ok(bytes.into())
}

/// Ciphertext sources. The caller supplies authenticated transport; Remote verifies complete objects before use.
#[async_trait::async_trait]
pub trait PeerObjects: Send + Sync {
    async fn get(&self, key: ObjectKey, lan: bool) -> Result<Bytes>;
    fn hedge_after(&self) -> std::time::Duration {
        std::time::Duration::from_millis(50)
    }
}

/// Where uploads go.
#[async_trait::async_trait]
pub trait ObjectSink: Send + Sync {
    async fn put(&self, key: &ObjectKey, bytes: Bytes) -> Result<()>;
}

#[async_trait::async_trait]
impl ObjectSink for Remote {
    async fn put(&self, key: &ObjectKey, bytes: Bytes) -> Result<()> {
        verify_object(key, &bytes)?;
        self.store.put(&self.path(key), bytes.into()).await?;
        Ok(())
    }
}

/// Mints presigned PUT URLs (`dwfs/1` `PresignPuts`, RW leases only).
#[async_trait::async_trait]
pub trait Presigner: Send + Sync {
    async fn presign(&self, keys: &[ObjectKey]) -> Result<Vec<String>>;

    /// With the headers each PUT must send: `PresignPuts` signs
    /// `If-None-Match: *` into S3 and R2 URLs, so they can't overwrite.
    async fn presign_with_headers(&self, keys: &[ObjectKey]) -> Result<Vec<PresignedPut>> {
        Ok(self
            .presign(keys)
            .await?
            .into_iter()
            .map(|url| PresignedPut {
                url,
                headers: Vec::new(),
            })
            .collect())
    }
}

/// One URL from [`Presigner::presign_with_headers`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresignedPut {
    /// `https://…`, or `file://<path>` for a `local` store on this node.
    pub url: String,
    pub headers: Vec<(String, String)>,
}

/// Uploads through presigned PUT URLs, so the runner never holds
/// credentials that could delete or overwrite (§12.3).
pub struct PresignedSink {
    presigner: Arc<dyn Presigner>,
    http: reqwest::Client,
}

impl PresignedSink {
    pub fn new(presigner: Arc<dyn Presigner>) -> Self {
        Self {
            presigner,
            http: reqwest::Client::new(),
        }
    }
}

#[async_trait::async_trait]
impl ObjectSink for PresignedSink {
    /// An object already stored counts as stored: a `412` from a PUT that
    /// can't overwrite, or a file already in place. Keys are content hashes.
    async fn put(&self, key: &ObjectKey, bytes: Bytes) -> Result<()> {
        verify_object(key, &bytes)?;
        let put = self
            .presigner
            .presign_with_headers(std::slice::from_ref(key))
            .await?
            .pop()
            .ok_or_else(|| Error::Other("no presigned URL returned".into()))?;
        if let Some(path) = put.url.strip_prefix("file://") {
            let path = std::path::PathBuf::from(path);
            return tokio::task::spawn_blocking(move || put_file(&path, &bytes))
                .await
                .map_err(|e| Error::Other(format!("presigned PUT: {e}")))?;
        }
        let mut req = self.http.put(&put.url).body(bytes);
        for (k, v) in &put.headers {
            req = req.header(k, v);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| Error::Other(format!("presigned PUT: {e}")))?;
        match resp.status() {
            s if s.is_success() || s == reqwest::StatusCode::PRECONDITION_FAILED => Ok(()),
            s => Err(Error::Other(format!("presigned PUT: {s}"))),
        }
    }
}

fn verify_object(key: &ObjectKey, bytes: &[u8]) -> Result<()> {
    match key {
        ObjectKey::Pack(id) => crate::pack::Pack::parse(*id, bytes).map(|_| ()),
        ObjectKey::Snapshot(id) => {
            crate::snapshot::SnapshotObject::parse_for_id(*id, bytes).map(|_| ())
        }
    }
}

/// A `local` store's conditional PUT: written beside, then linked into place
/// only if nothing is there.
fn put_file(path: &std::path::Path, body: &[u8]) -> Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| Error::Other(format!("{} has no directory", path.display())))?;
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".{}.tmp", Uuid::new_v4()));
    std::fs::write(&tmp, body)?;
    std::fs::File::open(&tmp)?.sync_all()?;
    let linked = std::fs::hard_link(&tmp, path);
    std::fs::remove_file(&tmp).ok();
    match linked {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => Err(e.into()),
        _ => Ok(()),
    }
}

/// `dwfs/1` `LookupLocations` (§13.10): where entries live now, for dedup and
/// for hints a repack made stale. Implemented by `dwfsd`'s control-plane
/// client; called from blocking engine threads.
pub trait LocationIndex: Send + Sync {
    fn lookup(&self, ids: &[EntryId]) -> Result<Vec<Option<Location>>>;
}

#[cfg(test)]
mod peer_tests {
    use super::*;
    use std::sync::Mutex;
    struct Peers {
        lan: Option<Bytes>,
        wan: Bytes,
        calls: Mutex<Vec<bool>>,
    }
    #[async_trait::async_trait]
    impl PeerObjects for Peers {
        async fn get(&self, _: ObjectKey, lan: bool) -> Result<Bytes> {
            self.calls.lock().unwrap().push(lan);
            if lan {
                self.lan.clone().ok_or_else(|| Error::Missing("LAN".into()))
            } else {
                Ok(self.wan.clone())
            }
        }
    }
    #[tokio::test]
    async fn verifies_peer_objects_and_uses_wan_only_for_store_misses() {
        let mut writer = crate::pack::PackWriter::new();
        writer.add(crate::ids::EntryKind::Block, [7; 32], b"ciphertext");
        let pack = writer.finish();
        let key = ObjectKey::Pack(pack.id);
        let bytes = Bytes::from(pack.bytes);
        let store = Arc::new(object_store::memory::InMemory::new());
        let remote = Remote::new(
            store.clone(),
            "",
            Uuid::now_v7(),
            tokio::runtime::Handle::current(),
        );
        store
            .put(&remote.path(&key), bytes.clone().into())
            .await
            .unwrap();
        let peers = Arc::new(Peers {
            lan: Some(Bytes::from_static(b"corrupt")),
            wan: bytes.clone(),
            calls: Mutex::default(),
        });
        assert_eq!(
            remote
                .clone()
                .with_peers(peers.clone())
                .get(&key)
                .await
                .unwrap(),
            bytes
        );
        assert_eq!(
            *peers.calls.lock().unwrap(),
            vec![true],
            "a corrupt LAN response cannot win and WAN is not used for a stored object"
        );
        store.delete(&remote.path(&key)).await.unwrap();
        let peers = Arc::new(Peers {
            lan: None,
            wan: bytes.clone(),
            calls: Mutex::default(),
        });
        assert_eq!(
            remote
                .clone()
                .with_peers(peers.clone())
                .get(&key)
                .await
                .unwrap(),
            bytes
        );
        assert_eq!(*peers.calls.lock().unwrap(), vec![true, false]);
        let corrupt = Arc::new(Peers {
            lan: None,
            wan: Bytes::from_static(b"corrupt"),
            calls: Mutex::default(),
        });
        assert!(remote.with_peers(corrupt).get(&key).await.is_err());
    }

    #[tokio::test]
    async fn ordinary_store_stream_is_bounded_at_and_after_reported_size() {
        let store = Arc::new(object_store::memory::InMemory::new());
        let path = ObjPath::from("bounded");
        store
            .put(&path, Bytes::from_static(b"12345").into())
            .await
            .unwrap();
        let result = store.get(&path).await.unwrap();
        assert!(read_result_limited(result, 4, None).await.is_err());
        let result = store.get(&path).await.unwrap();
        assert_eq!(read_result_limited(result, 5, None).await.unwrap(), "12345");
        let staging = tempfile::tempdir().unwrap();
        let result = store.get(&path).await.unwrap();
        assert_eq!(
            read_result_limited(result, 5, Some(staging.path()))
                .await
                .unwrap(),
            "12345"
        );
        assert_eq!(std::fs::read_dir(staging.path()).unwrap().count(), 0);

        let mut lying = store.get(&path).await.unwrap();
        lying.meta.size = 4;
        assert!(read_result_limited(lying, 4, None).await.is_err());

        let mut short = store.get(&path).await.unwrap();
        short.meta.size = 6;
        assert!(read_result_limited(short, 6, None).await.is_err());
    }
}
