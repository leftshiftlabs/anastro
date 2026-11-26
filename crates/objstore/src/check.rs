//! `anastroctl cluster storage test` and `storage migrate` (§12.4), run on a node
//! with the store's root credentials.

use std::sync::Arc;
use std::time::Duration;

use anastro_api_types::storage::StoreCheck;
use anastro_config::StoreProvider;
use anyhow::{Context, bail};
use bytes::Bytes;
use futures::{StreamExt, TryStreamExt};
use object_store::path::Path;
use object_store::{ObjectStore, ObjectStoreExt, PutPayload};
use time::OffsetDateTime;
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

use crate::{Minter, Root, TempCredentials, pack_key, put_presigned, reader};

const PROBES: &str = "_anastro-probe";
const READINESS_PROBES: &str = "_anastro-readiness";
/// Presigned URLs and SigV4 itself tolerate less than this.
const MAX_SKEW: Duration = Duration::from_secs(300);

struct Checks(Vec<StoreCheck>);

impl Checks {
    fn record<T>(&mut self, name: &str, result: anyhow::Result<T>) -> Option<T> {
        let (ok, detail, value) = match result {
            Ok(v) => (true, None, Some(v)),
            Err(e) => (false, Some(format!("{e:#}")), None),
        };
        self.0.push(StoreCheck {
            name: name.into(),
            ok,
            detail,
        });
        value
    }

    fn note(&mut self, name: &str, detail: &str) {
        self.0.push(StoreCheck {
            name: name.into(),
            ok: true,
            detail: Some(detail.into()),
        });
    }
}

/// Put, get, range-get, list and delete a probe object, and compare the
/// store's clock with ours. With a `minter` (the workspaces store), also
/// store a pack through a presigned PUT, read it with minted credentials,
/// and prove neither can overwrite, delete, or read outside the org.
pub async fn test_store(root: &Root, minter: Option<&Minter>) -> Vec<StoreCheck> {
    let mut checks = Checks(Vec::new());
    let Some(store) = checks.record("open", root.object_store()) else {
        return checks.0;
    };
    let id = Uuid::now_v7();
    let probe = Path::from(format!("{PROBES}/{id}"));
    let body = probe_bytes(&id, 4096);

    let put = store.put(&probe, PutPayload::from(body.clone())).await;
    let stored = checks.record("put", put.map_err(Into::into)).is_some();
    if stored {
        checks.record(
            "get",
            async {
                let got = store.get(&probe).await?.bytes().await?;
                anyhow::ensure!(got == body, "read back {} bytes that differ", got.len());
                Ok(())
            }
            .await,
        );
        checks.record(
            "range-get",
            async {
                let got = store.get_range(&probe, 1000..1100).await?;
                anyhow::ensure!(got == body.slice(1000..1100), "the range differs");
                Ok(())
            }
            .await,
        );
        checks.record(
            "list",
            async {
                let found: Vec<_> = store.list(Some(&Path::from(PROBES))).try_collect().await?;
                anyhow::ensure!(
                    found.iter().any(|m| m.location == probe),
                    "the probe isn't listed"
                );
                Ok(())
            }
            .await,
        );
        checks.record(
            "delete",
            async {
                store.delete(&probe).await?;
                match store.head(&probe).await {
                    Err(object_store::Error::NotFound { .. }) => Ok(()),
                    Ok(_) => bail!("still there after deleting it"),
                    Err(e) => Err(e.into()),
                }
            }
            .await,
        );
    }
    if root.config.provider != StoreProvider::Local {
        checks.record("clock", skew(root).await);
    }
    if let Some(minter) = minter {
        lease_checks(&mut checks, root, &store, minter).await;
    }
    checks.0
}

/// A small write/read/delete check for automated readiness gates. The key is
/// unique to this attempt and namespaced by node. A best-effort delete runs
/// after every successful put, including when the read fails.
pub async fn readiness_probe(root: &Root, node: &str) -> anyhow::Result<()> {
    let store = root.object_store()?;
    let id = Uuid::now_v7();
    let node: String = node
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let key = Path::from(format!("{READINESS_PROBES}/{node}/{id}"));
    let body = probe_bytes(&id, 64);
    let put = tokio::time::timeout(Duration::from_secs(2), async {
        store.put(&key, PutPayload::from(body.clone())).await?;
        anyhow::Ok(())
    })
    .await;
    match put {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            let _ = tokio::time::timeout(Duration::from_secs(2), store.delete(&key)).await;
            return Err(e);
        }
        Err(e) => {
            let _ = tokio::time::timeout(Duration::from_secs(2), store.delete(&key)).await;
            return Err(e).context("readiness put timed out");
        }
    }

    let checked = tokio::time::timeout(Duration::from_secs(2), async {
        let got = store.get(&key).await?.bytes().await?;
        anyhow::ensure!(got == body, "readiness object differed");
        anyhow::Ok(())
    })
    .await;
    let deleted = tokio::time::timeout(Duration::from_secs(2), store.delete(&key))
        .await
        .context("readiness delete timed out")?;
    let checked = checked.context("readiness get timed out")?;
    checked?;
    deleted?;
    Ok(())
}

/// Whether the store answers with its root credentials, in one request: a
/// HEAD of a key that needn't exist, which a store that's reachable and takes
/// the credentials answers, found or not. `StoreUnreachable` (§10).
pub async fn reachable(root: &Root, within: Duration) -> anyhow::Result<()> {
    let store = root.object_store()?;
    let key = Path::from(format!("{PROBES}/reachable"));
    match tokio::time::timeout(within, store.head(&key)).await {
        Ok(Ok(_) | Err(object_store::Error::NotFound { .. })) => Ok(()),
        Ok(Err(e)) => Err(e.into()),
        Err(_) => bail!("no answer within {}s", within.as_secs()),
    }
}

async fn lease_checks(
    checks: &mut Checks,
    root: &Root,
    store: &Arc<dyn ObjectStore>,
    minter: &Minter,
) {
    let org = Uuid::now_v7();
    let pack = probe_bytes(&org, 8192);
    let pack_id = blake3::hash(&pack).to_hex().to_string();
    let key = Path::from(pack_key(org, &pack_id));
    let http = reqwest::Client::new();

    let presigned = checks.record(
        "presigned put",
        async {
            let put = minter.presign_put(org, &pack_id, Duration::from_secs(300))?;
            put_presigned(&http, &put, pack.clone()).await?;
            let got = store.get(&key).await?.bytes().await?;
            anyhow::ensure!(got == pack, "the stored pack differs");
            Ok(put)
        }
        .await,
    );
    if let Some(put) = &presigned {
        checks.record(
            "presigned put can't overwrite",
            async {
                let other = probe_bytes(&Uuid::now_v7(), 8192);
                let _ = put_presigned(&http, put, other).await;
                let got = store.get(&key).await?.bytes().await?;
                anyhow::ensure!(got == pack, "the pack was overwritten");
                Ok(())
            }
            .await,
        );
    }

    let outside = Path::from(format!("{PROBES}/{org}-outside"));
    let wrote_outside = store
        .put(&outside, PutPayload::from(Bytes::from_static(b"outside")))
        .await
        .is_ok();
    let until = OffsetDateTime::now_utc() + Duration::from_secs(120);
    if let Some(creds) = checks.record("mint read-only credentials", minter.mint(org, until).await)
    {
        if presigned.is_some() {
            checks.record(
                "read with them",
                async {
                    let got = reader(&creds)?
                        .get(&Path::from(format!("packs/{pack_id}")))
                        .await?
                        .bytes()
                        .await?;
                    anyhow::ensure!(got == pack, "read back a different pack");
                    Ok(())
                }
                .await,
            );
        }
        match &creds {
            TempCredentials::Local { .. } => checks.note(
                "they can't delete or leave the org",
                "a local store: runners on this node read the directory, read-only by convention",
            ),
            TempCredentials::S3 { .. } => {
                checks.record(
                    "they can't delete",
                    async {
                        let raw = raw(&creds)?;
                        let full = Path::from(format!(
                            "{}{}",
                            root.config.prefix(),
                            pack_key(org, &pack_id)
                        ));
                        let _ = raw.delete(&full).await;
                        store
                            .head(&key)
                            .await
                            .context("deleted with read-only credentials")?;
                        Ok(())
                    }
                    .await,
                );
                if wrote_outside {
                    checks.record(
                        "they can't read outside the org",
                        async {
                            let full = Path::from(format!("{}{outside}", root.config.prefix()));
                            match raw(&creds)?.get(&full).await {
                                Ok(_) => bail!("read {full} outside the org's prefix"),
                                Err(_) => Ok(()),
                            }
                        }
                        .await,
                    );
                }
            }
        }
    }
    store.delete(&key).await.ok();
    store.delete(&outside).await.ok();
}

/// The credentials as the store sees them: no prefix, nothing refused here.
fn raw(creds: &TempCredentials) -> anyhow::Result<Arc<dyn ObjectStore>> {
    match creds {
        TempCredentials::S3 {
            endpoint,
            region,
            bucket,
            path_style,
            access_key_id,
            secret_access_key,
            session_token,
            ..
        } => crate::s3(
            endpoint,
            region,
            bucket,
            *path_style,
            access_key_id,
            secret_access_key,
            session_token.as_deref(),
        ),
        TempCredentials::Local { .. } => bail!("a local store has no credentials"),
    }
}

/// The store's clock against ours, from the `Date` of any answer.
async fn skew(root: &Root) -> anyhow::Result<()> {
    let resp = reqwest::Client::new()
        .head(root.s3_endpoint()?)
        .timeout(Duration::from_secs(10))
        .send()
        .await?;
    let date = resp
        .headers()
        .get(reqwest::header::DATE)
        .context("the store's answer has no Date")?
        .to_str()?;
    let theirs = OffsetDateTime::parse(date, &time::format_description::well_known::Rfc2822)
        .with_context(|| format!("Date: {date}"))?;
    let skew = (theirs - OffsetDateTime::now_utc()).abs();
    anyhow::ensure!(
        skew <= MAX_SKEW,
        "the store's clock is {}s from this node's",
        skew.whole_seconds()
    );
    Ok(())
}

fn probe_bytes(seed: &Uuid, len: usize) -> Bytes {
    let mut out = vec![0; len];
    blake3::Hasher::new()
        .update(seed.as_bytes())
        .finalize_xof()
        .fill(&mut out);
    Bytes::from(out)
}

/// What [`migrate`] did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Migrated {
    pub copied: u64,
    pub present: u64,
    pub bytes: u64,
}

/// Copy every object from `from` to `to` (§12.4). Each is read back from
/// `to` and compared with the source by BLAKE3; a pack must also hash to
/// its ID. Objects `to` already holds with the same contents are left.
/// Content-addressed objects make a straight copy safe to run again.
pub async fn migrate(from: &Root, to: &Root) -> anyhow::Result<Migrated> {
    if to.config.read_only {
        bail!("storage.{} is read-only", to.name);
    }
    let src = from.object_store()?;
    let dst = to.object_store()?;
    let objects: Vec<_> = src.list(None).try_collect().await?;
    let results: Vec<anyhow::Result<(bool, u64)>> = futures::stream::iter(objects)
        .map(|meta| {
            let (src, dst) = (src.clone(), dst.clone());
            async move {
                let path = meta.location;
                let (hash, size) = digest(&src, &path).await?;
                if let Some(id) = pack_id(&path)
                    && id != hash.to_hex().as_str()
                {
                    bail!("{path}: its contents don't hash to its pack ID");
                }
                if let Ok(m) = dst.head(&path).await
                    && m.size == size
                    && digest(&dst, &path).await?.0 == hash
                {
                    return Ok((false, size));
                }
                copy(&src, &dst, &path).await?;
                let (copied, _) = digest(&dst, &path).await?;
                if copied != hash {
                    bail!("{path}: the copy differs from the source");
                }
                Ok((true, size))
            }
        })
        .buffer_unordered(8)
        .collect()
        .await;
    let mut done = Migrated::default();
    for r in results {
        let (copied, size) = r?;
        if copied {
            done.copied += 1;
            done.bytes += size;
        } else {
            done.present += 1;
        }
    }
    Ok(done)
}

fn pack_id(path: &Path) -> Option<&str> {
    let mut parts = path.as_ref().rsplit('/');
    let id = parts.next()?;
    (parts.next()? == "packs" && id.len() == 64).then_some(id)
}

async fn digest(store: &Arc<dyn ObjectStore>, path: &Path) -> anyhow::Result<(blake3::Hash, u64)> {
    let mut stream = store.get(path).await?.into_stream();
    let mut hasher = blake3::Hasher::new();
    let mut size = 0;
    while let Some(chunk) = stream.try_next().await? {
        size += chunk.len() as u64;
        hasher.update(&chunk);
    }
    Ok((hasher.finalize(), size))
}

async fn copy(
    src: &Arc<dyn ObjectStore>,
    dst: &Arc<dyn ObjectStore>,
    path: &Path,
) -> anyhow::Result<()> {
    let mut stream = src.get(path).await?.into_stream();
    let mut out = object_store::buffered::BufWriter::new(dst.clone(), path.clone());
    while let Some(chunk) = stream.try_next().await? {
        out.write_all(&chunk).await?;
    }
    out.shutdown().await?;
    Ok(())
}
