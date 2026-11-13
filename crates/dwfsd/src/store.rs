//! What a mount reaches through its lease: the workspaces store with the
//! lease's read-only credentials, uploads through presigned PUTs (§12.3),
//! the location index and `keyd` (the engine's seams: `Remote`,
//! `ObjectSink`, `LocationIndex`, `KeyProvider`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use anastro_agent_proto::dwfs_key::{self, UnwrapRequest as KeyRequest, WrappedKey};
use anastro_api_types::dwfs::{LookupLocations, PresignPuts};
use anastro_dwfs_engine::crypto::{Key32, KeyKind, KeyProvider, UnwrapRequest};
use anastro_dwfs_engine::ids::{EntryId, Location, PackId};
use anastro_dwfs_engine::remote::{LocationIndex, ObjectKey, ObjectSink, Remote, S3Config};
use anastro_dwfs_engine::{Error, Result};
use anyhow::Context;
use bytes::Bytes;
use data_encoding::{BASE64, HEXLOWER};
use object_store::CredentialProvider;
use object_store::aws::AwsCredential;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::control::{ControlPlane, Lease};

/// The lease a mount holds now: renewals replace it.
pub type LeaseCell = Arc<RwLock<Lease>>;

pub fn lease_id(l: &LeaseCell) -> Uuid {
    l.read().expect("lease").id
}

/// Where the lease's credentials reach (`anastro_api_types::storage`'s
/// shape; `dwfs/1`'s older one is S3 with no region).
#[derive(Debug, Clone, PartialEq)]
pub enum Access {
    S3 {
        endpoint: String,
        region: String,
        bucket: String,
        /// The store's prefix, before `o/<org>/`.
        prefix: String,
        path_style: bool,
        credential: AwsCredentialView,
    },
    Local {
        /// The store's directory joined with its prefix.
        dir: PathBuf,
    },
}

#[derive(Clone, PartialEq)]
pub struct AwsCredentialView {
    pub key_id: String,
    pub secret_key: String,
    pub token: Option<String>,
    pub expires_at: time::OffsetDateTime,
}

impl std::fmt::Debug for AwsCredentialView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AwsCredential")
            .field("key_id", &self.key_id)
            .finish_non_exhaustive()
    }
}

fn store_prefix(prefix: &str, org: Uuid) -> String {
    prefix
        .strip_suffix(&format!("o/{org}/"))
        .unwrap_or(prefix)
        .trim_matches('/')
        .to_owned()
}

/// The store the lease's credentials reach, if it carries any.
pub fn access(lease: &Lease) -> anyhow::Result<Option<Access>> {
    let Some(creds) = &lease.credentials else {
        return Ok(None);
    };
    let s = |k: &str| creds.get(k).and_then(|v| v.as_str()).map(str::to_owned);
    let need = |k: &str| s(k).with_context(|| format!("lease credentials: no {k}"));
    let expires_at = time::OffsetDateTime::parse(
        &need("expires_at")?,
        &time::format_description::well_known::Rfc3339,
    )
    .context("lease credentials: invalid expires_at")?;
    if expires_at <= time::OffsetDateTime::now_utc() || expires_at > lease.expires_at {
        anyhow::bail!("lease credentials are expired or outlive the lease");
    }
    let prefix = store_prefix(&need("prefix")?, lease.org);
    match s("provider").as_deref() {
        Some("local") => Ok(Some(Access::Local {
            dir: Path::new(&need("path")?).join(prefix),
        })),
        // `dwfs/1`'s shape for a `local` store: the directory as a file URL.
        None if s("endpoint").is_some_and(|e| e.starts_with("file://")) => {
            let endpoint = need("endpoint")?;
            Ok(Some(Access::Local {
                dir: Path::new(endpoint.trim_start_matches("file://")).join(prefix),
            }))
        }
        Some("s3") | None => Ok(Some(Access::S3 {
            endpoint: need("endpoint")?,
            region: s("region").unwrap_or_else(|| "auto".into()),
            bucket: need("bucket")?,
            prefix,
            path_style: creds
                .get("path_style")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            credential: AwsCredentialView {
                key_id: need("access_key_id")?,
                secret_key: need("secret_access_key")?,
                token: s("session_token"),
                expires_at,
            },
        })),
        Some(other) => anyhow::bail!("lease credentials for a {other:?} store"),
    }
}

/// Read-only S3 credentials that follow the lease's renewals.
#[derive(Debug)]
pub struct Renewed(RwLock<(Arc<AwsCredential>, time::OffsetDateTime)>);

impl Renewed {
    pub fn new(c: &AwsCredentialView) -> Arc<Self> {
        Arc::new(Self(RwLock::new((Arc::new(aws(c)), c.expires_at))))
    }

    pub fn set(&self, c: &AwsCredentialView) {
        *self.0.write().expect("credential") = (Arc::new(aws(c)), c.expires_at);
    }
}

fn aws(c: &AwsCredentialView) -> AwsCredential {
    AwsCredential {
        key_id: c.key_id.clone(),
        secret_key: c.secret_key.clone(),
        token: c.token.clone(),
    }
}

#[async_trait::async_trait]
impl CredentialProvider for Renewed {
    type Credential = AwsCredential;
    async fn get_credential(&self) -> object_store::Result<Arc<AwsCredential>> {
        let current = self.0.read().expect("credential");
        if current.1 <= time::OffsetDateTime::now_utc() {
            return Err(object_store::Error::Generic {
                store: "DWFS",
                source: "temporary storage credentials expired".into(),
            });
        }
        Ok(current.0.clone())
    }
}

/// The engine's reader for `access`; S3 credentials come from `renewed`.
pub fn remote(
    access: &Access,
    org: Uuid,
    renewed: Option<Arc<Renewed>>,
    handle: tokio::runtime::Handle,
) -> Result<Remote> {
    match access {
        Access::Local { dir } => Remote::local(dir, org, handle),
        Access::S3 {
            endpoint,
            region,
            bucket,
            prefix,
            path_style,
            credential,
        } => Remote::s3(
            S3Config {
                endpoint: Some(endpoint.clone()),
                region: region.clone(),
                bucket: bucket.clone(),
                prefix: prefix.clone(),
                path_style: *path_style,
                credentials: Some(renewed.unwrap_or_else(|| Renewed::new(credential))),
                ..Default::default()
            },
            org,
            handle,
        ),
    }
}

/// Uploads through `PresignPuts`: runners never hold credentials that can
/// write, delete or overwrite (§12.3). A `local` store's URLs are `file://`.
pub struct PresignedPuts {
    pub cp: Arc<dyn ControlPlane>,
    pub lease: LeaseCell,
    pub http: reqwest::Client,
}

#[async_trait::async_trait]
impl ObjectSink for PresignedPuts {
    async fn put(&self, key: &ObjectKey, bytes: Bytes) -> Result<()> {
        let req = match key {
            ObjectKey::Pack(p) => PresignPuts {
                packs: vec![p.to_string()],
                snapshots: vec![],
            },
            ObjectKey::Snapshot(s) => PresignPuts {
                packs: vec![],
                snapshots: vec![s.to_string()],
            },
        };
        let put = self
            .cp
            .presign(lease_id(&self.lease), &req)
            .await
            .map_err(|e| Error::Other(format!("PresignPuts: {e:#}")))?
            .pop()
            .ok_or_else(|| Error::Other("PresignPuts returned no URL".into()))?;
        if let Some(path) = put.url.strip_prefix("file://") {
            return put_file(Path::new(path), &bytes);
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
            // Already there: objects are content-addressed.
            s if s.is_success() || s == reqwest::StatusCode::PRECONDITION_FAILED => Ok(()),
            s => Err(Error::Other(format!("presigned PUT: {s}"))),
        }
    }
}

/// A conditional PUT on a directory: written beside, linked into place only
/// if nothing is there.
fn put_file(path: &Path, body: &[u8]) -> Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| Error::Other("an object path has a directory".into()))?;
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".{}.tmp", Uuid::now_v7()));
    std::fs::write(&tmp, body)?;
    std::fs::File::open(&tmp)?.sync_all()?;
    let linked = std::fs::hard_link(&tmp, path);
    let _ = std::fs::remove_file(&tmp);
    match linked {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => Err(e.into()),
        _ => Ok(()),
    }
}

/// `LookupLocations` for the engine's blocking threads.
pub struct Locations {
    pub cp: Arc<dyn ControlPlane>,
    pub lease: LeaseCell,
    pub handle: tokio::runtime::Handle,
}

impl LocationIndex for Locations {
    fn lookup(&self, ids: &[EntryId]) -> Result<Vec<Option<Location>>> {
        let req = LookupLocations {
            lease: lease_id(&self.lease),
            ids: ids.iter().map(|e| HEXLOWER.encode(&e.id)).collect(),
        };
        let found = block_on(&self.handle, self.cp.lookup(&req))
            .map_err(|e| Error::Other(format!("LookupLocations: {e:#}")))?;
        let by_id: HashMap<String, _> = found
            .locations
            .into_iter()
            .map(|l| (l.id.clone(), l))
            .collect();
        ids.iter()
            .zip(&req.ids)
            .map(|(e, hex)| {
                by_id
                    .get(hex)
                    .map(|l| {
                        Ok(Location {
                            kind: e.kind,
                            id: e.id,
                            pack_id: l
                                .pack
                                .parse::<PackId>()
                                .map_err(|_| Error::corrupt("a pack ID from the catalog"))?,
                            offset: l.offset,
                            len: l.len,
                        })
                    })
                    .transpose()
            })
            .collect()
    }
}

fn block_on<F: Future>(handle: &tokio::runtime::Handle, f: F) -> F::Output {
    match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(|| h.block_on(f))
        }
        _ => handle.block_on(f),
    }
}

/// `keyd` over `dwfs-key/1` (§13.13): the lease token proves the lease, and
/// the connection the host agent's endpoint.
pub struct Keyd(pub Arc<dyn ControlPlane>);

#[async_trait::async_trait]
impl KeyProvider for Keyd {
    async fn unwrap(&self, req: UnwrapRequest<'_>) -> Result<Key32> {
        let (kind, lineage) = match req.kind {
            KeyKind::Ock => (dwfs_key::KeyKind::Ock, None),
            KeyKind::Lmk => (dwfs_key::KeyKind::Lmk, Some(req.lineage)),
        };
        let resp = self
            .0
            .unwrap(&KeyRequest {
                token: req.lease_token.to_owned(),
                keys: vec![WrappedKey {
                    kind,
                    lineage,
                    wrapped: BASE64.encode(req.wrapped),
                }],
            })
            .await
            .map_err(|e| Error::Key(format!("keyd: {e:#}")))?;
        let key = resp
            .keys
            .first()
            .ok_or_else(|| Error::Key("keyd returned no key".into()))?;
        let bytes = Zeroizing::new(
            BASE64
                .decode(key.key.as_bytes())
                .map_err(|_| Error::Key("keyd returned a key that isn't base64".into()))?,
        );
        let arr: [u8; 32] = bytes
            .as_slice()
            .try_into()
            .map_err(|_| Error::Key("keyd returned a key that isn't 32 bytes".into()))?;
        Ok(Key32::from_bytes(arr))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lease(creds: serde_json::Value) -> Lease {
        serde_json::from_value(serde_json::json!({
            "id": Uuid::nil(), "mode": "rw", "epoch": 1,
            "org": "00000000-0000-0000-0000-000000000001",
            "workspace": Uuid::nil(), "lineage": Uuid::nil(),
            "expires_at": "2030-01-01T00:00:00Z", "token": "t",
            "credentials": creds, "renew_every_secs": 15, "pause_after_secs": 30,
        }))
        .unwrap()
    }

    #[test]
    fn reads_both_credential_shapes() {
        let org = "00000000-0000-0000-0000-000000000001";
        let s3 = lease(serde_json::json!({
            "provider": "s3", "endpoint": "https://x.r2", "region": "auto",
            "bucket": "ws", "prefix": format!("cl/o/{org}/"), "path_style": true,
            "access_key_id": "k", "secret_access_key": "s", "session_token": "t",
            "expires_at": "2030-01-01T00:00:00Z",
        }));
        let Some(Access::S3 {
            prefix,
            path_style,
            credential,
            ..
        }) = access(&s3).unwrap()
        else {
            panic!()
        };
        assert_eq!((prefix.as_str(), path_style), ("cl", true));
        assert_eq!(credential.token.as_deref(), Some("t"));

        // `dwfs/1`'s struct: no provider tag, no region.
        let old = lease(serde_json::json!({
            "endpoint": "https://x.r2", "bucket": "ws", "prefix": format!("o/{org}/"),
            "access_key_id": "k", "secret_access_key": "s",
            "expires_at": "2030-01-01T00:00:00Z",
        }));
        assert!(
            matches!(access(&old).unwrap(), Some(Access::S3 { region, prefix, .. }) if region == "auto" && prefix.is_empty())
        );

        let local = lease(serde_json::json!({
            "provider": "local", "path": "/srv/ws", "prefix": format!("o/{org}/"),
            "expires_at": "2030-01-01T00:00:00Z",
        }));
        assert_eq!(
            access(&local).unwrap(),
            Some(Access::Local {
                dir: "/srv/ws/".into()
            })
        );
        assert_eq!(access(&lease(serde_json::Value::Null)).unwrap(), None);
    }

    #[test]
    fn rejects_expired_credentials_and_credentials_beyond_the_lease() {
        let credentials = |expires_at: &str| {
            serde_json::json!({
                "provider": "s3", "endpoint": "https://x.r2", "region": "auto",
                "bucket": "ws", "prefix": "o/00000000-0000-0000-0000-000000000001/",
                "path_style": true, "access_key_id": "k", "secret_access_key": "s",
                "expires_at": expires_at,
            })
        };
        assert!(access(&lease(credentials("2020-01-01T00:00:00Z"))).is_err());
        assert!(access(&lease(credentials("2040-01-01T00:00:00Z"))).is_err());
    }
}
