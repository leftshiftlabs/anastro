//! Repacking (§13.8), keyless: live entries' ciphertext is copied into a new
//! pack, the location index moves to it in one transaction, and the old packs
//! become superseded, deleted after `delete_after` like tombstoned ones.

use std::collections::HashMap;
use std::time::Duration;

use anastro_db::Db;
use anastro_dwfs_engine::limits::PACK_WIRE_MAX;
use anyhow::{Context, bail};
use serde::Serialize;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::format::{self, EntryKind};
use crate::ids::{ObjectId, PackId, pack_key};
use crate::store::ObjectStore;

#[derive(Debug, Clone)]
pub struct RepackPolicy {
    /// Repack a pack whose live bytes fall below this share of its size.
    pub min_live_ratio: f64,
    /// And packs smaller than this, older than `small_older_than`.
    pub small_below: u64,
    pub small_older_than: Duration,
    /// `[filesystem] pack_size.target`: how much one new pack takes.
    pub target: u64,
}

impl Default for RepackPolicy {
    fn default() -> Self {
        Self {
            min_live_ratio: 0.5,
            small_below: 1 << 20,
            small_older_than: Duration::from_secs(24 * 3600),
            target: 12 << 20,
        }
    }
}

impl RepackPolicy {
    pub fn from_config(fs: &anastro_config::Filesystem) -> anyhow::Result<Self> {
        let mut p = Self {
            min_live_ratio: fs.repack.min_live_ratio,
            ..Self::default()
        };
        if let Some(small) = &fs.repack.small_pack {
            p.small_below =
                parse_size(&small.below).context("filesystem.repack.small_pack.below")?;
            p.small_older_than = humantime::parse_duration(&small.older_than)
                .context("filesystem.repack.small_pack.older_than")?;
        }
        if let Some(size) = &fs.pack_size {
            p.target = parse_size(&size.target).context("filesystem.pack_size.target")?;
        }
        Ok(p)
    }
}

/// `12MiB`, `8KiB`, `1GiB`, or plain bytes.
pub fn parse_size(s: &str) -> anyhow::Result<u64> {
    let s = s.trim();
    let split = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (n, unit) = s.split_at(split);
    let n: u64 = n.parse().with_context(|| format!("{s:?} is not a size"))?;
    let mult = match unit.trim() {
        "" | "B" => 1,
        "KiB" => 1 << 10,
        "MiB" => 1 << 20,
        "GiB" => 1 << 30,
        other => bail!("unknown size unit {other:?} (B, KiB, MiB, GiB)"),
    };
    n.checked_mul(mult).context("size overflows")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackStat {
    pub id: PackId,
    pub size: u64,
    pub live_bytes: u64,
    pub written_at: OffsetDateTime,
}

/// Which live packs to rewrite, grouped into new packs of at most
/// `target` live bytes, oldest first (packs written together stay together).
pub fn plan(policy: &RepackPolicy, packs: &[PackStat]) -> Vec<Vec<PackStat>> {
    plan_at(policy, packs, OffsetDateTime::now_utc())
}

pub fn plan_at(
    policy: &RepackPolicy,
    packs: &[PackStat],
    now: OffsetDateTime,
) -> Vec<Vec<PackStat>> {
    let sparse = |p: &PackStat| (p.live_bytes as f64) < policy.min_live_ratio * p.size as f64;
    let small =
        |p: &PackStat| p.size < policy.small_below && p.written_at < now - policy.small_older_than;
    let mut candidates: Vec<&PackStat> = packs
        .iter()
        .filter(|p| p.size > 0 && p.live_bytes > 0 && (sparse(p) || small(p)))
        .collect();
    candidates.sort_by_key(|p| (p.written_at, p.id.clone()));
    let mut groups: Vec<Vec<PackStat>> = Vec::new();
    let mut group: Vec<PackStat> = Vec::new();
    let mut bytes = 0;
    for p in candidates {
        if !group.is_empty() && bytes + p.live_bytes > policy.target {
            groups.push(std::mem::take(&mut group));
            bytes = 0;
        }
        bytes += p.live_bytes;
        group.push(p.clone());
    }
    if !group.is_empty() {
        groups.push(group);
    }
    // Rewriting one small pack that's all live gains nothing.
    groups.retain(|g| g.len() > 1 || sparse(&g[0]));
    groups
}

#[derive(Debug, Clone, Serialize)]
pub struct Repacked {
    pub old: Vec<String>,
    pub new: String,
    pub entries: usize,
    pub bytes: u64,
}

/// Rewrite `group`'s live entries (`live`: per pack ID, the live IDs located
/// in it) into one new pack.
pub async fn run(
    db: &Db,
    store: &dyn ObjectStore,
    org: Uuid,
    group: &[PackStat],
    live: &HashMap<String, Vec<ObjectId>>,
) -> anyhow::Result<Option<Repacked>> {
    let mut data: Vec<(ObjectId, EntryKind, bytes::Bytes)> = Vec::new();
    let mut old = Vec::new();
    let mut versions = HashMap::new();
    for p in group {
        let Some(ids) = live.get(p.id.as_str()) else {
            continue;
        };
        let key = pack_key(org, &p.id);
        let bytes = store
            .get_limited(&key, PACK_WIRE_MAX)
            .await?
            .with_context(|| format!("{key} isn't in the store"))?;
        let index: HashMap<ObjectId, format::PackEntry> = format::pack_index(&p.id, &bytes)
            .with_context(|| key.clone())?
            .into_iter()
            .map(|e| (e.id, e))
            .collect();
        for id in ids {
            let e = index
                .get(id)
                .with_context(|| format!("{key}'s index has no {id}"))?;
            data.push((
                *id,
                e.kind,
                bytes.slice(e.offset as usize..(e.offset + u64::from(e.len)) as usize),
            ));
        }
        old.push(p.id.to_string());
        versions.insert(p.id.to_string(), p.written_at);
    }
    if data.is_empty() {
        return Ok(None);
    }
    old.sort();
    old.dedup();
    let refs: Vec<(ObjectId, EntryKind, &[u8])> = data
        .iter()
        .map(|(id, k, b)| (*id, *k, b.as_ref()))
        .collect();
    let (new, bytes, index) = format::encode_pack(&refs);
    anyhow::ensure!(
        bytes.len() as u64 <= PACK_WIRE_MAX,
        "repacked object exceeds the pack wire limit"
    );
    if old.contains(&new.to_string()) {
        return Ok(None);
    }
    let size = bytes.len() as u64;
    store
        .put(&pack_key(org, &new), bytes.into())
        .await
        .context("uploading the new pack")?;

    let ids: Vec<Vec<u8>> = index.iter().map(|e| e.id.0.to_vec()).collect();
    let offsets: Vec<i64> = index.iter().map(|e| e.offset as i64).collect();
    let live_bytes: i64 = index.iter().map(|e| i64::from(e.len)).sum();
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    // RegisterLocations locks packs before locations. Match that order so an
    // exact registration retry cannot deadlock with repacking the same pack.
    let locked: Vec<(String, OffsetDateTime)> = sqlx::query_as(
        "select id, written_at from dwfs.packs \
          where org_id = $1 and id = any($2) and state = 'live' \
          order by id for update",
    )
    .bind(org)
    .bind(&old)
    .fetch_all(&mut *tx)
    .await?;
    anyhow::ensure!(
        locked.len() == old.len()
            && locked
                .iter()
                .all(|(id, written_at)| versions.get(id) == Some(written_at)),
        "a source pack changed while it was repacked"
    );
    sqlx::query(
        "insert into dwfs.packs (org_id, id, size, live_bytes) values ($1, $2, $3, $4) \
         on conflict (org_id, id) do update set state = 'live', written_at = now(), live_bytes = excluded.live_bytes",
    )
    .bind(org)
    .bind(new.as_str())
    .bind(size as i64)
    .bind(live_bytes)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "update dwfs.locations l set pack_id = $2, \"offset\" = v.off \
           from unnest($3::bytea[], $4::int8[]) as v(id, off) \
          where l.org_id = $1 and l.id = v.id and l.pack_id = any($5)",
    )
    .bind(org)
    .bind(new.as_str())
    .bind(&ids)
    .bind(&offsets)
    .bind(&old)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "update dwfs.packs set state = 'superseded', state_changed_at = now(), live_bytes = 0 \
          where org_id = $1 and id = any($2) and state = 'live'",
    )
    .bind(org)
    .bind(&old)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    tracing::info!(%org, new = %new, old = ?old, "repacked");
    Ok(Some(Repacked {
        old,
        new: new.to_string(),
        entries: index.len(),
        bytes: size,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(parse_size("12MiB").unwrap(), 12 << 20);
        assert_eq!(parse_size("8KiB").unwrap(), 8192);
        assert_eq!(parse_size("100").unwrap(), 100);
        assert!(parse_size("1MB").is_err());
    }

    #[test]
    fn plans_sparse_and_small() {
        let now = OffsetDateTime::now_utc();
        let old = now - time::Duration::days(2);
        let p = |n: u8, size, live, at| PackStat {
            id: PackId::of(&[n]),
            size,
            live_bytes: live,
            written_at: at,
        };
        let policy = RepackPolicy {
            target: 10 << 20,
            ..RepackPolicy::default()
        };
        let packs = [
            p(1, 12 << 20, 1 << 20, old),  // sparse
            p(2, 12 << 20, 11 << 20, old), // dense
            p(3, 100, 100, old),           // small, old
            p(4, 100, 100, now),           // small, new
            p(5, 12 << 20, 0, old),        // nothing live: GC tombstones it
        ];
        let groups = plan_at(&policy, &packs, now);
        assert_eq!(groups.len(), 1);
        let ids: Vec<_> = groups[0].iter().map(|p| p.id.clone()).collect();
        assert_eq!(ids.len(), 2);
        assert!(ids.contains(&packs[0].id) && ids.contains(&packs[2].id));

        // A lone small pack isn't rewritten.
        assert!(plan_at(&policy, &packs[2..4], now).is_empty());
    }
}
