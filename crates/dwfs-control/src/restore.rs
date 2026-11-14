//! Restores and GC safety (§13.14), and adopting orphans (§13.7).
//!
//! A point-in-time restore rewinds the catalog while the store keeps
//! everything written since. `machined` calls `dwfs.begin_restore(T)` once
//! the restored database is up: every branch epoch is bumped and every lease
//! expired, so runners are fenced and their newer snapshots fail the CAS
//! (Orphaned); and GC waits for [`reindex`], which it runs first on its next
//! pass, to learn the packs and snapshots uploaded since `T`.

use std::collections::{HashMap, HashSet};

use anastro_api_types::dwfs::AdoptOutcome;
use anastro_db::Db;
use anastro_dwfs_engine::limits::{PACK_WIRE_MAX, SNAPSHOT_WIRE_MAX};
use anyhow::Context;
use serde::Serialize;
use sqlx::{Connection, PgConnection};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::catalog::{self, Error, Lease, Result};
use crate::format::{self, FOOTER_LEN, SnapshotObject};
use crate::ids::{Key, ObjectId, PackId, SnapshotId, pack_key, parse_key, snapshot_key};
use crate::mark;
use crate::store::{EnumerationBudget, ObjectStore, list_bounded};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RestoreState {
    pub restore_target: Option<OffsetDateTime>,
    pub restore_started_at: Option<OffsetDateTime>,
    /// GC is paused until a reindex since then succeeds.
    pub reindex_since: Option<OffsetDateTime>,
    pub last_gc_at: Option<OffsetDateTime>,
    /// `anastroctl cluster fs gc --now`: the latest request no pass has served yet.
    pub gc_requested_at: Option<OffsetDateTime>,
}

pub async fn state(conn: &mut PgConnection) -> Result<RestoreState> {
    let (restore_target, restore_started_at, reindex_since, last_gc_at, gc_requested_at) =
        sqlx::query_as(
            "select restore_target, restore_started_at, reindex_since, last_gc_at, \
                    gc_requested_at from dwfs.state",
        )
        .fetch_one(conn)
        .await?;
    Ok(RestoreState {
        restore_target,
        restore_started_at,
        reindex_since,
        last_gc_at,
        gc_requested_at,
    })
}

/// The last GC pass's report.
pub async fn last_gc(conn: &mut PgConnection) -> Result<Option<serde_json::Value>> {
    let (report,) = sqlx::query_as("select last_gc from dwfs.state")
        .fetch_one(conn)
        .await?;
    Ok(report)
}

/// Enter `fs-restore` mode (§13.14) for a catalog restored to `target` (none:
/// the end of the archive).
pub async fn begin_restore(conn: &mut PgConnection, target: Option<OffsetDateTime>) -> Result<()> {
    sqlx::query("select dwfs.begin_restore($1)")
        .bind(target)
        .execute(conn)
        .await?;
    Ok(())
}

/// `anastroctl cluster fs gc --now`: the `schedd` leader runs a pass soon, and a pass
/// that starts after the returned time serves it.
pub async fn request_gc(conn: &mut PgConnection) -> Result<OffsetDateTime> {
    let (at,) = sqlx::query_as(
        "update dwfs.state set gc_requested_at = clock_timestamp() returning gc_requested_at",
    )
    .fetch_one(conn)
    .await?;
    Ok(at)
}

/// `anastroctl cluster fs reindex --since <T>`: GC pauses and reindexes first.
pub async fn request_reindex(conn: &mut PgConnection, since: OffsetDateTime) -> Result<()> {
    sqlx::query("update dwfs.state set reindex_since = least(coalesce(reindex_since, $1), $1)")
        .bind(since)
        .execute(conn)
        .await?;
    Ok(())
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ReindexReport {
    #[serde(with = "time::serde::rfc3339::option")]
    pub since: Option<OffsetDateTime>,
    pub packs_added: usize,
    pub locations_added: u64,
    pub snapshots_added: usize,
    /// Snapshots since `since` whose ancestry the catalog doesn't reach: kept
    /// in the store, not attached.
    pub unattached_snapshots: Vec<String>,
    pub unknown_orgs: Vec<Uuid>,
}

/// Rebuild `packs` and `locations` from the pack indexes in the store, for
/// objects written since `since`, and record the snapshots uploaded since as
/// Orphaned, so they're kept for `orphan_retention` and adoptable. Clears
/// the restore state when done.
pub async fn reindex(
    db: &Db,
    store: &dyn ObjectStore,
    since: OffsetDateTime,
) -> anyhow::Result<ReindexReport> {
    let mut report = ReindexReport {
        since: Some(since),
        ..ReindexReport::default()
    };
    let objects = list_bounded(store, "o/", EnumerationBudget::default())
        .await
        .context("listing the store")?;
    let mut orgs: HashMap<Uuid, bool> = HashMap::new();
    let mut snapshots = Vec::new();
    for obj in objects.iter().filter(|o| o.last_modified >= since) {
        let Some(key) = parse_key(&obj.key) else {
            continue;
        };
        let org = match &key {
            Key::Pack(o, _) | Key::Snapshot(o, _) => *o,
        };
        if !known_org(db, &mut orgs, org).await? {
            if !report.unknown_orgs.contains(&org) {
                report.unknown_orgs.push(org);
            }
            continue;
        }
        match key {
            Key::Pack(org, pack) => {
                if let Some(n) = index_pack(db, store, org, &pack, obj.size, obj.last_modified)
                    .await
                    .with_context(|| format!("indexing {}", obj.key))?
                {
                    report.packs_added += 1;
                    report.locations_added += n;
                }
            }
            Key::Snapshot(org, id) => snapshots.push((org, id, obj.key.clone())),
        }
    }

    // Snapshots, parents first: each takes its parent's workspace.
    let mut pending: Vec<(Uuid, SnapshotObject, String)> = Vec::new();
    for (org, id, key) in snapshots {
        let mut conn = db.read().await?;
        if catalog::find_snapshot(&mut conn, &id).await?.is_some() {
            continue;
        }
        drop(conn);
        let Some(bytes) = store.get_limited(&key, SNAPSHOT_WIRE_MAX).await? else {
            continue;
        };
        let obj = SnapshotObject::decode(&bytes).with_context(|| key.clone())?;
        anyhow::ensure!(obj.id() == &id, "{key} holds snapshot {}", obj.id());
        pending.push((org, obj, key));
    }
    loop {
        let mut progress = false;
        let mut rest = Vec::new();
        for (org, obj, key) in pending {
            let mut conn = db.write().await?;
            let parent = match &obj.header.parent {
                Some(p) => catalog::find_snapshot(&mut conn, p).await?,
                None => None,
            };
            match parent {
                Some(p) if p.org == org => {
                    import(&mut conn, &obj, &key, org, p.lineage, p.workspace).await?;
                    report.snapshots_added += 1;
                    progress = true;
                }
                _ => rest.push((org, obj, key)),
            }
        }
        pending = rest;
        if !progress || pending.is_empty() {
            break;
        }
    }
    report.unattached_snapshots = pending.iter().map(|(_, o, _)| o.id().to_string()).collect();

    let mut conn = db.write().await?;
    sqlx::query(
        "update dwfs.state set restore_target = null, restore_started_at = null, reindex_since = null \
          where reindex_since >= $1",
    )
    .bind(since)
    .execute(&mut *conn)
    .await?;
    tracing::info!(?report, "reindexed the workspaces store");
    Ok(report)
}

async fn known_org(db: &Db, cache: &mut HashMap<Uuid, bool>, org: Uuid) -> anyhow::Result<bool> {
    if let Some(&k) = cache.get(&org) {
        return Ok(k);
    }
    let mut conn = db.write().await?;
    let (exists,): (bool,) = sqlx::query_as("select exists (select from auth.orgs where id = $1)")
        .bind(org)
        .fetch_one(&mut *conn)
        .await?;
    if exists {
        catalog::ensure_org(&mut conn, org).await?;
    }
    cache.insert(org, exists);
    Ok(exists)
}

/// Add a pack the catalog doesn't know, with its index's locations. None if
/// it knew it.
async fn index_pack(
    db: &Db,
    store: &dyn ObjectStore,
    org: Uuid,
    pack: &PackId,
    size: u64,
    written_at: OffsetDateTime,
) -> anyhow::Result<Option<u64>> {
    {
        let mut conn = db.read().await?;
        let known: Option<(i32,)> =
            sqlx::query_as("select 1 from dwfs.packs where org_id = $1 and id = $2")
                .bind(org)
                .bind(pack.as_str())
                .fetch_optional(&mut *conn)
                .await?;
        if known.is_some() {
            return Ok(None);
        }
    }
    let entries = read_index(store, &pack_key(org, pack), size).await?;
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    sqlx::query(
        "insert into dwfs.packs (org_id, id, size, written_at) values ($1, $2, $3, $4) on conflict do nothing",
    )
    .bind(org)
    .bind(pack.as_str())
    .bind(size as i64)
    .bind(written_at)
    .execute(&mut *tx)
    .await?;
    let ids: Vec<Vec<u8>> = entries.iter().map(|e| e.id.0.to_vec()).collect();
    let offsets: Vec<i64> = entries.iter().map(|e| e.offset as i64).collect();
    let lens: Vec<i32> = entries.iter().map(|e| e.len as i32).collect();
    let added = sqlx::query(
        "insert into dwfs.locations (org_id, id, pack_id, \"offset\", len) \
         select $1, v.id, $2, v.off, v.len from unnest($3::bytea[], $4::int8[], $5::int4[]) as v(id, off, len) \
         on conflict (org_id, id) do update \
             set pack_id = excluded.pack_id, \"offset\" = excluded.\"offset\", len = excluded.len \
           where exists (select from dwfs.packs p where p.org_id = dwfs.locations.org_id \
                           and p.id = dwfs.locations.pack_id and p.state <> 'live')",
    )
    .bind(org)
    .bind(pack.as_str())
    .bind(&ids)
    .bind(&offsets)
    .bind(&lens)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(Some(added))
}

/// A pack's index, with two range reads (§13.8).
pub async fn read_index(
    store: &dyn ObjectStore,
    key: &str,
    size: u64,
) -> anyhow::Result<Vec<format::PackEntry>> {
    let tail = FOOTER_LEN as u64;
    anyhow::ensure!(size <= PACK_WIRE_MAX, "{key} exceeds the pack wire limit");
    anyhow::ensure!(size >= tail, "{key} is too short to be a pack");
    let footer = format::decode_footer(&store.get_range(key, size - tail, size).await?)?;
    let range = anastro_dwfs_engine::pack::validate_layout(size, &footer)?;
    let index = store.get_range(key, range.start, range.end).await?;
    anyhow::ensure!(
        index.len() as u64 == range.end - range.start,
        "{key}: short index read"
    );
    Ok(format::decode_index(&index, &footer)?)
}

/// Record a snapshot from the store as Orphaned and uploaded, with its
/// manifest read.
async fn import(
    conn: &mut PgConnection,
    obj: &SnapshotObject,
    key: &str,
    org: Uuid,
    lineage: Uuid,
    workspace: Uuid,
) -> Result<()> {
    let mut tx = conn.begin().await?;
    sqlx::query(
        "insert into dwfs.snapshots (id, org_id, lineage_id, workspace_id, parent, epoch, state, format_version, \
                                     manifest_key, portable_at, orphaned_at, manifest_ingested_at, verified_at, \
                                     verified_object_size, verified_object_digest, verified_manifest_digest, verified_body_digest) \
         values ($1, $2, $3, $4, $5, $6, 'orphaned', $7, $8, now(), now(), now(), now(), $9, $10, $11, $12) \
         on conflict do nothing",
    )
    .bind(obj.id().as_str())
    .bind(org)
    .bind(lineage)
    .bind(workspace)
    .bind(obj.header.parent.as_ref().map(SnapshotId::as_str))
    .bind(obj.header.epoch)
    .bind(&obj.header.format_version)
    .bind(key)
    .bind(i64::try_from(obj.object_size).map_err(|_| Error::Invalid("snapshot too large".into()))?)
    .bind(&obj.object_digest)
    .bind(&obj.manifest_digest)
    .bind(&obj.body_digest)
    .execute(&mut *tx)
    .await?;
    crate::gc::insert_manifest(&mut tx, obj).await?;
    tx.commit().await?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdoptResult {
    pub outcome: AdoptOutcome,
    pub missing_objects: Vec<String>,
    pub missing_packs: Vec<String>,
}

const MAX_MISSING: usize = 100;

/// `AdoptOrphan(snapshot_id, branch)` under the caller's RW lease on the
/// branch: verify that every pack the snapshot reaches exists, then move the
/// head to it (the CAS under the lease's epoch; the head it replaces stays in
/// the branch's history). A snapshot the catalog doesn't hold (sealed after
/// a restore's target, §13.14) is read from the store with any ancestors it
/// also lacks.
pub async fn adopt_orphan(
    db: &Db,
    store: &dyn ObjectStore,
    runner: &str,
    lease: uuid::Uuid,
    snapshot: &SnapshotId,
) -> Result<AdoptResult> {
    let l = {
        let mut conn = db.write().await?;
        let l = catalog::held_lease(&mut conn, runner, lease, true).await?;
        if !catalog::current(&mut conn, &l).await? {
            return Err(Error::Fenced);
        }
        l
    };
    import_chain(db, store, &l, snapshot).await?;

    // The snapshot's ancestry, root first, with every manifest read.
    let mut chain: Vec<catalog::Snapshot> = Vec::new();
    {
        let mut conn = db.read().await?;
        let mut at = Some(snapshot.clone());
        while let Some(id) = at {
            let s = catalog::get_snapshot(&mut conn, &id).await?;
            at = s.parent.clone();
            chain.push(s);
        }
    }
    chain.reverse();
    if chain.last().is_some_and(|s| s.lineage != l.lineage) {
        return Err(Error::Forbidden(
            "the snapshot is in another lineage than the lease".into(),
        ));
    }
    if chain.iter().any(|s| s.verification.is_none()) {
        return Err(Error::Conflict(
            "an unverified snapshot cannot be adopted or made portable".into(),
        ));
    }
    let mut nodes = Vec::with_capacity(chain.len());
    for (i, s) in chain.iter().enumerate() {
        let mut conn = db.read().await?;
        let (ingested,): (bool,) = sqlx::query_as(
            "select manifest_ingested_at is not null from dwfs.snapshots where id = $1",
        )
        .bind(s.id.as_str())
        .fetch_one(&mut *conn)
        .await?;
        drop(conn);
        if !ingested
            && !crate::gc::ingest(db, store, s.id.as_str(), &s.manifest_key)
                .await
                .map_err(Error::Store)?
        {
            return Err(Error::Conflict(format!(
                "snapshot {}'s ref manifest isn't in the store",
                s.id
            )));
        }
        let mut conn = db.read().await?;
        let rows: Vec<(Vec<u8>, i64)> =
            sqlx::query_as("select id, refs from dwfs.manifest_entries where snapshot_id = $1")
                .bind(s.id.as_str())
                .fetch_all(&mut *conn)
                .await?;
        nodes.push(mark::Node {
            parent: i.checked_sub(1),
            changes: rows
                .into_iter()
                .map(|(id, refs)| (ObjectId::from_slice(&id).expect("32-byte ID"), refs))
                .collect(),
            ..mark::Node::default()
        });
    }
    let reach: Vec<ObjectId> = mark::reach(&nodes, nodes.len() - 1).into_iter().collect();

    // Every object located, every pack present.
    let found: Vec<(Vec<u8>, String, String)> = {
        let mut conn = db.read().await?;
        let raw: Vec<Vec<u8>> = reach.iter().map(|i| i.0.to_vec()).collect();
        sqlx::query_as(
            "select l.id, l.pack_id, p.state from dwfs.locations l \
               join dwfs.packs p on p.org_id = l.org_id and p.id = l.pack_id \
              where l.org_id = $1 and l.id = any($2)",
        )
        .bind(l.org)
        .bind(&raw)
        .fetch_all(&mut *conn)
        .await?
    };
    let located: HashSet<ObjectId> = found
        .iter()
        .filter(|(_, _, state)| state != "deleting")
        .filter_map(|(id, _, _)| ObjectId::from_slice(id))
        .collect();
    let missing_objects: Vec<String> = reach
        .iter()
        .filter(|id| !located.contains(id))
        .take(MAX_MISSING)
        .map(ToString::to_string)
        .collect();
    let mut packs: Vec<String> = found.iter().map(|(_, p, _)| p.clone()).collect();
    packs.sort();
    packs.dedup();
    let mut missing_packs = Vec::new();
    for p in &packs {
        let id: PackId = p.parse().map_err(Error::Invalid)?;
        if store
            .head(&pack_key(l.org, &id))
            .await
            .map_err(Error::Store)?
            .is_none()
        {
            missing_packs.push(p.clone());
        }
    }
    if !missing_objects.is_empty() || !missing_packs.is_empty() {
        missing_packs.truncate(MAX_MISSING);
        return Ok(AdoptResult {
            outcome: AdoptOutcome::MissingPacks,
            missing_objects,
            missing_packs,
        });
    }

    let branch = l.branch.expect("RW lease");
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let states: Vec<(String, String)> = sqlx::query_as(
        "select id, state from dwfs.packs where org_id = $1 and id = any($2) for update",
    )
    .bind(l.org)
    .bind(&packs)
    .fetch_all(&mut *tx)
    .await?;
    let deleting: Vec<String> = states
        .into_iter()
        .filter(|(_, s)| s == "deleting")
        .map(|(id, _)| id)
        .collect();
    if !deleting.is_empty() {
        return Ok(AdoptResult {
            outcome: AdoptOutcome::MissingPacks,
            missing_objects: Vec::new(),
            missing_packs: deleting,
        });
    }
    sqlx::query(
        "update dwfs.packs set state = 'live', state_changed_at = now() \
          where org_id = $1 and id = any($2) and state in ('tombstoned', 'superseded')",
    )
    .bind(l.org)
    .bind(&packs)
    .execute(&mut *tx)
    .await?;
    let moved: Option<(Uuid,)> = sqlx::query_as(
        "update dwfs.branches b set head = $2, updated_at = now() \
          where b.id = $1 and b.epoch = $3 \
            and exists (select from dwfs.leases l where l.id = $4 and l.branch_id = b.id \
                        and l.epoch = b.epoch and l.runner = $5 and l.released_at is null) \
         returning b.id",
    )
    .bind(branch)
    .bind(snapshot.as_str())
    .bind(l.epoch)
    .bind(l.id)
    .bind(runner)
    .fetch_optional(&mut *tx)
    .await?;
    if moved.is_none() {
        return Err(Error::Fenced);
    }
    let ids: Vec<&str> = chain.iter().map(|s| s.id.as_str()).collect();
    sqlx::query("update dwfs.snapshots set unreferenced_at = null where id = any($1)")
        .bind(&ids)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "update dwfs.snapshots set orphaned_at = null, \
                portable_at = coalesce(portable_at, now()), state = 'portable', \
                committed_at = coalesce(committed_at, now()), branch_id = coalesce(branch_id, $2) \
          where id = any($1) and verified_at is not null and (state = 'orphaned' or id = $3)",
    )
    .bind(&ids)
    .bind(branch)
    .bind(snapshot.as_str())
    .execute(&mut *tx)
    .await?;
    sqlx::query("update dwfs.snapshots set branch_id = $2, committed_at = now() where id = $1")
        .bind(snapshot.as_str())
        .bind(branch)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(AdoptResult {
        outcome: AdoptOutcome::Ok,
        missing_objects: Vec::new(),
        missing_packs: Vec::new(),
    })
}

/// Read the snapshot and the ancestors the catalog lacks from the store, and
/// record them (parents first) as Orphaned in the lease's workspace, unless
/// a known ancestor puts them elsewhere.
async fn import_chain(
    db: &Db,
    store: &dyn ObjectStore,
    l: &Lease,
    snapshot: &SnapshotId,
) -> Result<()> {
    let mut chain: Vec<(SnapshotObject, String)> = Vec::new();
    let mut at = Some(snapshot.clone());
    let mut anchor = None;
    while let Some(id) = at {
        let mut conn = db.read().await?;
        if let Some(s) = catalog::find_snapshot(&mut conn, &id).await? {
            anchor = Some(s);
            break;
        }
        drop(conn);
        if chain.len() >= 10_000 {
            return Err(Error::Invalid("ancestry too long to import".into()));
        }
        let key = snapshot_key(l.org, &id);
        let bytes = store
            .get_limited(&key, SNAPSHOT_WIRE_MAX)
            .await
            .map_err(Error::Store)?
            .ok_or(Error::NotFound("snapshot"))?;
        let obj = SnapshotObject::decode(&bytes).map_err(|e| Error::Invalid(e.to_string()))?;
        if obj.id() != &id {
            return Err(Error::Invalid(format!("{key} holds another snapshot")));
        }
        at = obj.header.parent.clone();
        chain.push((obj, key));
    }
    let (lineage, workspace) = match &anchor {
        Some(a) if a.org != l.org => {
            return Err(Error::Forbidden("the snapshot is in another org".into()));
        }
        Some(a) => (a.lineage, a.workspace),
        None => (l.lineage, l.workspace),
    };
    let mut conn = db.write().await?;
    for (obj, key) in chain.iter().rev() {
        import(&mut conn, obj, key, l.org, lineage, workspace).await?;
    }
    Ok(())
}
