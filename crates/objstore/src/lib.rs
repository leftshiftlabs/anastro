//! Named object stores (§12): a `[storage.<name>]` as an `object_store`
//! client, the object layout, runners' lease-scoped credentials and
//! per-pack presigned PUTs (§12.3), and the store checks and migration
//! `anastroctl cluster storage` runs on a node (§12.4).
//!
//! Root credentials come from the node's secrets and stay on the control
//! plane: `schedd` collects garbage with them, `apid` mints and presigns with
//! them. Runners only ever hold a [`TempCredentials`] and [`PresignedPut`]s.

mod bounded_http;
mod check;
pub mod garage;
mod mint;
mod readonly;
pub mod sigv4;

use std::path::Path;
use std::sync::Arc;

use anastro_config::{Store, StoreProvider};
use anyhow::{Context, bail};
use object_store::ClientOptions;
use object_store::aws::{AmazonS3, AmazonS3Builder};
use object_store::list::{PaginatedListOptions, PaginatedListStore};
use object_store::local::LocalFileSystem;
use object_store::prefix::PrefixStore;
use uuid::Uuid;

pub use anastro_api_types::storage::{PresignedPut, TempCredentials};
pub use check::{Migrated, migrate, reachable, readiness_probe, test_store};
pub use mint::Minter;
pub use object_store::{self, ObjectStore, ObjectStoreExt};
pub use readonly::ReadOnly;

/// The largest encoded or decoded ListObjectsV2 response accepted from a
/// remote S3-compatible service. Eight MiB covers 1,000 maximum-length S3
/// keys even after XML entity escaping, plus the fixed per-object fields. The
/// transport applies this before the XML collector can reserve or buffer it.
pub const LIST_RESPONSE_BODY_LIMIT: usize = 8 * 1024 * 1024;

const LIST_RESPONSE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// An org's objects in the workspaces store (§12.2).
pub fn org_prefix(org: Uuid) -> String {
    format!("o/{org}/")
}

/// A pack: `pack_id` is BLAKE3 of its bytes, hex.
pub fn pack_key(org: Uuid, pack_id: &str) -> String {
    format!("o/{org}/packs/{pack_id}")
}

/// A snapshot's ref manifest and snapshot object.
pub fn snapshot_key(org: Uuid, snapshot: &str) -> String {
    format!("o/{org}/snap/{snapshot}")
}

/// A large Pi Durable payload (§6.6).
pub fn payload_key(org: Uuid, digest: &str) -> String {
    format!("o/{org}/pd/{digest}")
}

/// A store with its root credentials, as the control plane holds it.
#[derive(Clone)]
pub struct Root {
    pub name: String,
    pub config: Store,
    access_key_id: Option<String>,
    secret_access_key: Option<String>,
    /// `garage`: its bucket, and where its gateway is reached.
    garage: Option<(String, String)>,
}

impl std::fmt::Debug for Root {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Root")
            .field("name", &self.name)
            .field("provider", &self.config.provider)
            .finish_non_exhaustive()
    }
}

impl Root {
    /// `[storage.<name>]` with its credentials from the secrets directory
    /// (`secret:a/b` is `<secrets>/a/b`).
    pub fn load(name: &str, config: &Store, secrets: &Path) -> anyhow::Result<Self> {
        if config.provider == StoreProvider::Garage {
            let key = garage::GatewayKey::load(secrets, name)?;
            return Ok(Self::garage(name, config, &key));
        }
        Ok(Self {
            name: name.to_owned(),
            config: config.clone(),
            access_key_id: config
                .access_key_id
                .as_ref()
                .map(|s| read_secret(secrets, s))
                .transpose()?,
            secret_access_key: config
                .secret_access_key
                .as_ref()
                .map(|s| read_secret(secrets, s))
                .transpose()?,
            garage: None,
        })
    }

    /// A `garage` store with its root credentials from `key` (§12.5).
    pub fn garage(name: &str, config: &Store, key: &garage::GatewayKey) -> Self {
        let (id, secret) = key.root(name);
        Self {
            name: name.to_owned(),
            config: config.clone(),
            access_key_id: Some(id),
            secret_access_key: Some(secret),
            garage: Some((
                anastro_config::garage_bucket(name),
                anastro_config::GARAGE_FORWARD_URL.into(),
            )),
        }
    }

    /// A `garage` store's gateway somewhere else than the local forwarder:
    /// tests.
    pub fn with_gateway(mut self, url: &str) -> Self {
        if let Some((_, endpoint)) = &mut self.garage {
            *endpoint = url.trim_end_matches('/').into();
        }
        self
    }

    /// A store from the config by name.
    pub fn from_config(
        cfg: &anastro_config::Config,
        name: &str,
        secrets: &Path,
    ) -> anyhow::Result<Self> {
        let store = cfg
            .storage
            .get(name)
            .with_context(|| format!("no [storage.{name}]"))?;
        Self::load(name, store, secrets)
    }

    /// The store under its prefix, with the root credentials. A `read_only`
    /// store refuses every write.
    pub fn object_store(&self) -> anyhow::Result<Arc<dyn ObjectStore>> {
        Ok(self.object_store_with_pages()?.0)
    }

    /// The store and, for an S3-compatible provider, its single-request page
    /// client. DWFS uses the latter so it can enforce request and work limits
    /// without relying on `ObjectStore::list`'s internally paged stream.
    pub fn object_store_with_pages(
        &self,
    ) -> anyhow::Result<(Arc<dyn ObjectStore>, Option<PageStore>)> {
        let (store, pages): (Arc<dyn ObjectStore>, Option<PageStore>) = match self.config.provider {
            StoreProvider::Local => {
                let store =
                    Arc::new(local(self.config.path.as_deref().with_context(|| {
                        format!("storage.{} has no path", self.name)
                    })?)?);
                (store, None)
            }
            StoreProvider::R2 | StoreProvider::S3 | StoreProvider::Garage => {
                let (Some(key), Some(secret)) = (&self.access_key_id, &self.secret_access_key)
                else {
                    bail!("storage.{} has no credentials", self.name);
                };
                let s3 = s3_client(
                    &self.s3_endpoint()?,
                    self.config.region(),
                    self.bucket()?,
                    self.config.path_style(),
                    key,
                    secret,
                    None,
                )?;
                let pages = PageStore::new(s3.clone(), self.config.prefix());
                (prefixed(Arc::new(s3), self.config.prefix()), Some(pages))
            }
        };
        let store = if self.config.read_only {
            Arc::new(ReadOnly::new(store))
        } else {
            store
        };
        Ok((store, pages))
    }

    pub(crate) fn bucket(&self) -> anyhow::Result<&str> {
        if let Some((bucket, _)) = &self.garage {
            return Ok(bucket);
        }
        self.config
            .bucket
            .as_deref()
            .with_context(|| format!("storage.{} has no bucket", self.name))
    }

    pub(crate) fn s3_endpoint(&self) -> anyhow::Result<String> {
        if let Some((_, endpoint)) = &self.garage {
            return Ok(endpoint.clone());
        }
        self.config
            .s3_endpoint()
            .with_context(|| format!("storage.{} has no S3 endpoint", self.name))
    }

    pub(crate) fn sigv4(&self) -> anyhow::Result<sigv4::Credentials<'_>> {
        match (&self.access_key_id, &self.secret_access_key) {
            (Some(k), Some(s)) => Ok(sigv4::Credentials {
                access_key_id: k,
                secret_access_key: s,
                session_token: None,
            }),
            _ => bail!("storage.{} has no credentials", self.name),
        }
    }
}

/// One response from an S3-compatible ListObjectsV2 request.
#[derive(Debug)]
pub struct ObjectPage {
    pub objects: Vec<object_store::ObjectMeta>,
    pub continuation: Option<String>,
}

/// A single-request listing client for the root store. The regular
/// `ObjectStore` interface deliberately hides remote page boundaries; DWFS
/// needs them to put a hard ceiling on requests and response metadata.
#[derive(Debug, Clone)]
pub struct PageStore {
    store: AmazonS3,
    prefix: String,
}

impl PageStore {
    fn new(store: AmazonS3, prefix: &str) -> Self {
        let prefix = object_store::path::Path::from(prefix).to_string();
        Self {
            store,
            prefix: if prefix.is_empty() {
                String::new()
            } else {
                format!("{prefix}/")
            },
        }
    }

    /// Make exactly one list request. `prefix` and returned object locations
    /// are relative to the configured store prefix.
    pub async fn list_page(
        &self,
        prefix: &str,
        continuation: Option<String>,
        max_keys: usize,
    ) -> anyhow::Result<ObjectPage> {
        let full_prefix = format!("{}{prefix}", self.prefix);
        anyhow::ensure!(
            (1..=1_000).contains(&max_keys),
            "ListObjectsV2 max-keys must be between 1 and 1000"
        );
        let page = self
            .store
            .list_paginated(
                Some(&full_prefix),
                PaginatedListOptions {
                    max_keys: Some(max_keys),
                    page_token: continuation,
                    ..PaginatedListOptions::default()
                },
            )
            .await
            .with_context(|| format!("listing {prefix}"))?;
        let base = object_store::path::Path::from(self.prefix.trim_end_matches('/'));
        let mut objects = page.result.objects;
        for object in &mut objects {
            if self.prefix.is_empty() {
                continue;
            }
            let location = object.location.clone();
            object.location = location
                .prefix_match(&base)
                .with_context(|| format!("listed object {} is outside the store prefix", location))?
                .collect();
        }
        Ok(ObjectPage {
            objects,
            continuation: page.page_token,
        })
    }
}

/// What a runner reads with its lease's credentials: the org's objects only,
/// read-only. Keys are relative to the org's prefix (`packs/<id>`).
pub fn reader(creds: &TempCredentials) -> anyhow::Result<Arc<dyn ObjectStore>> {
    if creds.expires_at() <= time::OffsetDateTime::now_utc() {
        bail!("the temporary storage credentials expired");
    }
    let store = match creds {
        TempCredentials::S3 {
            endpoint,
            region,
            bucket,
            prefix,
            path_style,
            access_key_id,
            secret_access_key,
            session_token,
            ..
        } => prefixed(
            s3(
                endpoint,
                region,
                bucket,
                *path_style,
                access_key_id,
                secret_access_key,
                session_token.as_deref(),
            )?,
            prefix,
        ),
        TempCredentials::Local { path, prefix, .. } => {
            Arc::new(local(&Path::new(path).join(prefix).to_string_lossy())?)
        }
    };
    Ok(Arc::new(ReadOnly::new(store)))
}

/// Store one pack through a presigned PUT. A pack already stored (the URL
/// can't overwrite it) counts as stored: pack IDs are content hashes.
pub async fn put_presigned(
    http: &reqwest::Client,
    put: &PresignedPut,
    body: bytes::Bytes,
) -> anyhow::Result<()> {
    if put.expires_at <= time::OffsetDateTime::now_utc() {
        bail!("the presigned PUT for {} has expired", put.pack_id);
    }
    if let Some(path) = put.url.strip_prefix("file://") {
        return put_file(Path::new(path), &body);
    }
    let mut req = http.put(&put.url).body(body);
    for (k, v) in &put.headers {
        req = req.header(k, v);
    }
    let resp = req.send().await.context("uploading a pack")?;
    match resp.status() {
        s if s.is_success() => Ok(()),
        reqwest::StatusCode::PRECONDITION_FAILED => Ok(()),
        s => bail!(
            "uploading pack {}: {s}: {}",
            put.pack_id,
            resp.text().await.unwrap_or_default()
        ),
    }
}

/// A `local` store's equivalent of a conditional PUT: written beside, then
/// linked into place only if nothing is there.
fn put_file(path: &Path, body: &[u8]) -> anyhow::Result<()> {
    let dir = path.parent().context("a pack path has a directory")?;
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".{}.tmp", Uuid::now_v7()));
    std::fs::write(&tmp, body)?;
    std::fs::File::open(&tmp)?.sync_all()?;
    let linked = std::fs::hard_link(&tmp, path);
    std::fs::remove_file(&tmp).ok();
    match linked {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e).with_context(|| format!("writing {}", path.display())),
    }
}

pub(crate) fn s3(
    endpoint: &str,
    region: &str,
    bucket: &str,
    path_style: bool,
    key: &str,
    secret: &str,
    token: Option<&str>,
) -> anyhow::Result<Arc<dyn ObjectStore>> {
    Ok(Arc::new(s3_client(
        endpoint, region, bucket, path_style, key, secret, token,
    )?))
}

fn s3_client(
    endpoint: &str,
    region: &str,
    bucket: &str,
    path_style: bool,
    key: &str,
    secret: &str,
    token: Option<&str>,
) -> anyhow::Result<AmazonS3> {
    s3_client_with_list_policy(
        endpoint,
        region,
        bucket,
        path_style,
        key,
        secret,
        token,
        LIST_RESPONSE_BODY_LIMIT,
        LIST_RESPONSE_TIMEOUT,
    )
}

#[allow(clippy::too_many_arguments)]
fn s3_client_with_list_policy(
    endpoint: &str,
    region: &str,
    bucket: &str,
    path_style: bool,
    key: &str,
    secret: &str,
    token: Option<&str>,
    list_response_limit: usize,
    request_timeout: std::time::Duration,
) -> anyhow::Result<AmazonS3> {
    let mut b = AmazonS3Builder::new()
        .with_endpoint(endpoint)
        .with_region(region)
        .with_bucket_name(bucket)
        .with_access_key_id(key)
        .with_secret_access_key(secret)
        .with_virtual_hosted_style_request(!path_style)
        .with_allow_http(endpoint.starts_with("http://"))
        .with_client_options(
            ClientOptions::new()
                .with_timeout(request_timeout)
                .with_allow_http(endpoint.starts_with("http://")),
        )
        .with_http_connector(bounded_http::ListResponseConnector::new(
            list_response_limit,
        ));
    if let Some(token) = token {
        b = b.with_token(token);
    }
    Ok(b.build()?)
}

fn prefixed(store: Arc<dyn ObjectStore>, prefix: &str) -> Arc<dyn ObjectStore> {
    if prefix.trim_matches('/').is_empty() {
        store
    } else {
        Arc::new(PrefixStore::new(store, prefix.trim_end_matches('/')))
    }
}

fn local(path: &str) -> anyhow::Result<LocalFileSystem> {
    std::fs::create_dir_all(path).with_context(|| format!("creating {path}"))?;
    Ok(LocalFileSystem::new_with_prefix(path)?)
}

/// `secret:a/b` from `dir`: `<dir>/a/b` in the node's secrets, or `<dir>/a.b`
/// in a unit's systemd credentials (§8.6), whose names are flat. Paths have
/// no `.`, so the two can't be confused.
pub(crate) fn read_secret(
    dir: &Path,
    secret: &anastro_config::SecretRef,
) -> anyhow::Result<String> {
    let tree = dir.join(secret.path());
    let path = if tree.exists() {
        tree
    } else {
        dir.join(secret.path().replace('/', "."))
    };
    std::fs::read_to_string(&path)
        .map(|s| s.trim_end().to_owned())
        .with_context(|| format!("{secret}: reading {}", path.display()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn secrets_read_from_a_tree_or_a_units_credentials() {
        let dir = std::env::temp_dir().join(format!("anastro-objstore-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("a")).unwrap();
        std::fs::write(dir.join("a/b"), "tree\n").unwrap();
        std::fs::write(dir.join("c.d"), "flat").unwrap();
        let read = |r: &str| super::read_secret(&dir, &r.parse().unwrap());
        assert_eq!(read("secret:a/b").unwrap(), "tree");
        assert_eq!(read("secret:c/d").unwrap(), "flat");
        assert!(read("secret:e/f").is_err());
        std::fs::remove_dir_all(dir).ok();
    }
}
