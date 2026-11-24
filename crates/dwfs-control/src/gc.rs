//! GC and accounting (§13.12), run by the `schedd` leader on
//! `[filesystem.gc] schedule` with [`run_once`]. Keyless: it reads ref
//! manifests and pack indexes, which hold only keyed-hash IDs.
//!
//! Per org: find the live snapshots (§13.11) and the ancestors their
//! manifests are relative to; read new manifests into the catalog; mark the
//! IDs live snapshots reach; repack sparse and small packs; tombstone packs
//! with nothing live once `grace` has passed since their last upload; delete
//! packs superseded or tombstoned for `delete_after` (two-phase, §13.14);
//! collect snapshots nothing needs after `delete_after`; refresh usage.
//!
//! Deletion waits while a live snapshot committed within `delete_after` has no
//! ref manifest in the store yet: GC can't know what it reaches.
//!
//! Orgs deleted (`dwfs.deleted_orgs`) more than `delete_after` ago lose
//! everything under `o/<org>/`, and then their row.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use anastro_db::Db;
use anastro_dwfs_engine::limits::SNAPSHOT_WIRE_MAX;
use anyhow::Context;
use serde::Serialize;
use sqlx::PgConnection;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::format::SnapshotObject;
use crate::ids::{ObjectId, PackId, SnapshotId, org_prefix, pack_key};
use crate::mark::{self, Node};
use crate::repack::{self, RepackPolicy};
use crate::restore;
use crate::store::{EnumerationBudget, ObjectStore, list_bounded};

/// Held for a whole pass, so two `schedd`s never collect at once.
pub const GC_LOCK: i64 = 0x6477_6673_2d67_6300;

#[derive(Debug, Clone)]
pub struct GcOptions {
    pub grace: Duration,
    pub delete_after: Duration,
    pub orphan_retention: Duration,
    /// `[machines.history]`: per branch not retired, the last `keep_last`
    /// commits and those younger than `keep_age` (§13.11).
    pub history_keep_last: u32,
    pub history_keep_age: Duration,
    pub repack: Option<RepackPolicy>,
    /// More retention roots: queries taking the org (`$1`, uuid) and returning
    /// snapshot IDs (one text column). Thread checkpoint links still reachable
    /// in Pi Durable's log are one (§13.11, §6.6).
    pub extra_roots: Vec<String>,
}

impl Default for GcOptions {
    fn default() -> Self {
        Self {
            grace: Duration::from_secs(24 * 3600),
            delete_after: Duration::from_secs(7 * 24 * 3600),
            orphan_retention: Duration::from_secs(30 * 24 * 3600),
            history_keep_last: 50,
            history_keep_age: Duration::from_secs(30 * 24 * 3600),
            repack: Some(RepackPolicy::default()),
            extra_roots: Vec::new(),
        }
    }
}

impl GcOptions {
    pub fn from_config(cfg: &anastro_config::Config) -> anyhow::Result<Self> {
        Self::from_parts(&cfg.filesystem, &cfg.machines.history)
    }

    pub fn from_parts(
        fs: &anastro_config::Filesystem,
        history: &anastro_config::MachineHistory,
    ) -> anyhow::Result<Self> {
        let d = |name: &str, v: &str| {
            humantime::parse_duration(v).map_err(|e| anyhow::anyhow!("{name}: {e}"))
        };
        Ok(Self {
            grace: d("filesystem.gc.grace", &fs.gc.grace)?,
            delete_after: d("filesystem.gc.delete_after", &fs.gc.delete_after)?,
            orphan_retention: d("filesystem.gc.orphan_retention", &fs.gc.orphan_retention)?,
            history_keep_last: history.keep_last,
            history_keep_age: d("machines.history.keep_age", &history.keep_age)?,
            repack: Some(RepackPolicy::from_config(fs)?),
            extra_roots: Vec::new(),
        })
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct GcReport {
    /// When the pass began, by the database's clock: it serves requests
    /// (`anastroctl cluster fs gc --now`) made before then.
    #[serde(with = "time::serde::rfc3339::option")]
    pub started_at: Option<OffsetDateTime>,
    /// Why nothing ran.
    pub skipped: Option<String>,
    pub reindex: Option<restore::ReindexReport>,
    pub orgs: Vec<OrgReport>,
    pub deleted_orgs: Vec<DeletedOrgReport>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct DeletedOrgReport {
    pub org: Uuid,
    /// Objects this pass deleted under `o/<org>/`.
    pub deleted_objects: usize,
    /// Nothing is left: the org is forgotten.
    pub done: bool,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct OrgReport {
    pub org: Uuid,
    pub snapshots: usize,
    pub live_snapshots: usize,
    pub manifests_read: usize,
    /// Live snapshots (or their ancestors) whose ref manifest isn't readable.
    pub missing_manifests: Vec<String>,
    /// Deletion waited for those manifests.
    pub deletion_blocked: bool,
    pub live_objects: usize,
    /// Live IDs with no location yet (uploads under way).
    pub unlocated_objects: usize,
    pub repacked: Vec<repack::Repacked>,
    pub tombstoned: Vec<String>,
    pub revived: usize,
    pub deleted_packs: Vec<String>,
    /// In the store, not in the catalog: reindex them (§13.14); never deleted.
    pub unknown_packs: usize,
    pub deleted_snapshots: Vec<String>,
    pub errors: Vec<String>,
}

/// One GC pass over every org. The pass holds [`GC_LOCK`]; with the catalog
/// restored (§13.14) it first reindexes the store, and collects nothing
/// unless that succeeds.
pub async fn run_once(
    db: &Db,
    store: &dyn ObjectStore,
    opts: &GcOptions,
) -> anyhow::Result<GcReport> {
    // On the pool directly: a pass must not hold off a write pause (§6.2).
    let mut lock = db.pool().acquire().await?;
    let (started,): (OffsetDateTime,) = sqlx::query_as("select clock_timestamp()")
        .fetch_one(&mut *lock)
        .await?;
    let (locked,): (bool,) = sqlx::query_as("select pg_try_advisory_lock($1)")
        .bind(GC_LOCK)
        .fetch_one(&mut *lock)
        .await?;
    if !locked {
        return Ok(GcReport {
            started_at: Some(started),
            skipped: Some("another GC pass is running".into()),
            ..GcReport::default()
        });
    }
    let result = pass(db, store, opts).await;
    sqlx::query("select pg_advisory_unlock($1)")
        .bind(GC_LOCK)
        .execute(&mut *lock)
        .await
        .ok();
    let mut report = result?;
    report.started_at = Some(started);
    let mut conn = db.write().await?;
    sqlx::query(
        "update dwfs.state set last_gc_at = now(), last_gc = $1, \
                gc_requested_at = case when gc_requested_at <= $2 then null else gc_requested_at end",
    )
    .bind(serde_json::to_value(&report)?)
    .bind(started)
        .execute(&mut *conn)
        .await?;
    Ok(report)
}

async fn pass(db: &Db, store: &dyn ObjectStore, opts: &GcOptions) -> anyhow::Result<GcReport> {
    let mut report = GcReport::default();
    let state = {
        let mut conn = db.read().await?;
        restore::state(&mut conn).await?
    };
    if let Some(since) = state.reindex_since {
        report.reindex = Some(
            restore::reindex(db, store, since)
                .await
                .context("reindexing after a restore; GC waits for it")?,
        );
    }
    let orgs: Vec<(Uuid,)> = {
        let mut conn = db.read().await?;
        sqlx::query_as("select org_id from dwfs.orgs order by org_id")
            .fetch_all(&mut *conn)
            .await?
    };
    for (org,) in orgs {
        match collect_org(db, store, opts, org).await {
            Ok(r) => report.orgs.push(r),
            // Deleted while GC was at it: the next pass sweeps its prefix.
            Err(e) if !dwfs_org(db, org).await? => {
                tracing::info!(%org, error = format!("{e:#}"), "the org was deleted during GC");
            }
            Err(e) => return Err(e),
        }
    }
    report.deleted_orgs = collect_deleted(db, store, opts).await?;
    Ok(report)
}

async fn dwfs_org(db: &Db, org: Uuid) -> anyhow::Result<bool> {
    let mut conn = db.read().await?;
    Ok(
        sqlx::query_scalar("select exists (select from dwfs.orgs where org_id = $1)")
            .bind(org)
            .fetch_one(&mut *conn)
            .await?,
    )
}

/// At most this many pages of a deleted org's objects per pass.
const DELETED_PAGES: usize = 64;

/// Delete everything under `o/<org>/` of each org deleted more than
/// `delete_after` ago (the PITR window, §13.14), page by page; once a listing
/// finds nothing, drop the org's row and its quota accounting. Its KEK is
/// long gone, so none of it could be read.
async fn collect_deleted(
    db: &Db,
    store: &dyn ObjectStore,
    opts: &GcOptions,
) -> anyhow::Result<Vec<DeletedOrgReport>> {
    let due: Vec<(Uuid,)> = {
        let mut conn = db.read().await?;
        sqlx::query_as(
            "select org_id from dwfs.deleted_orgs \
              where deleted_at < now() - make_interval(secs => $1) order by deleted_at",
        )
        .bind(secs(opts.delete_after))
        .fetch_all(&mut *conn)
        .await?
    };
    let mut out = Vec::with_capacity(due.len());
    for (org,) in due {
        let mut r = DeletedOrgReport {
            org,
            ..DeletedOrgReport::default()
        };
        let prefix = org_prefix(org);
        for _ in 0..DELETED_PAGES {
            let page = match store.list_page(&prefix, None, 1_000).await {
                Ok(p) => p,
                Err(e) => {
                    r.errors.push(format!("listing {prefix}: {e:#}"));
                    break;
                }
            };
            if page.objects.is_empty() {
                r.done = true;
                break;
            }
            let mut failed = false;
            for o in page.objects {
                // A store that lists outside the prefix gets nothing deleted.
                if !o.key.starts_with(&prefix) {
                    r.errors
                        .push(format!("listing {prefix} returned {}", o.key));
                    failed = true;
                    break;
                }
                match store.delete(&o.key).await {
                    Ok(()) => r.deleted_objects += 1,
                    Err(e) => {
                        r.errors.push(format!("{}: {e:#}", o.key));
                        failed = true;
                    }
                }
            }
            if failed {
                break;
            }
        }
        if r.done {
            let mut conn = db.write().await?;
            let mut tx = conn.begin().await?;
            sqlx::query("delete from dwfs.object_quotas where org_id = $1")
                .bind(org)
                .execute(&mut *tx)
                .await?;
            sqlx::query("delete from dwfs.deleted_orgs where org_id = $1")
                .bind(org)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            tracing::info!(%org, objects = r.deleted_objects, "collected a deleted org's objects");
        }
        out.push(r);
    }
    Ok(out)
}

fn secs(d: Duration) -> f64 {
    d.as_secs_f64()
}

fn ago(d: Duration) -> OffsetDateTime {
    OffsetDateTime::now_utc() - d
}

/// Snapshot IDs in the catalog that are retention roots in the org
/// (§13.11), with what [`GcOptions::extra_roots`] adds.
pub async fn roots(
    conn: &mut PgConnection,
    org: Uuid,
    opts: &GcOptions,
) -> anyhow::Result<HashSet<String>> {
    let rows: Vec<(Option<String>,)> = sqlx::query_as(
        "select b.head from dwfs.branches b join dwfs.workspaces w on w.id = b.workspace_id \
          where w.org_id = $1 and b.retired_at is null and b.head is not null \
         union \
         select h.id from ( \
             select s.id, s.committed_at, \
                    row_number() over (partition by s.branch_id order by s.seq desc) as n \
               from dwfs.snapshots s join dwfs.branches b on b.id = s.branch_id \
              where s.org_id = $1 and b.retired_at is null and s.committed_at is not null) h \
          where h.n <= $2 or h.committed_at > now() - make_interval(secs => $3) \
         union \
         select p.snapshot_id from dwfs.pins p join dwfs.snapshots s on s.id = p.snapshot_id \
          where s.org_id = $1 \
         union \
         select l.snapshot_id from dwfs.leases l \
          where l.org_id = $1 and l.released_at is null and l.expires_at > now() \
         union \
         select id from dwfs.snapshots \
          where org_id = $1 and state = 'orphaned' and orphaned_at > now() - make_interval(secs => $4) \
         union \
         select unnest(r.snapshot_ids) from dwfs.retain_sets r \
           join dwfs.workspaces w on w.id = r.workspace_id where w.org_id = $1",
    )
    .bind(org)
    .bind(i64::from(opts.history_keep_last))
    .bind(secs(opts.history_keep_age))
    .bind(secs(opts.orphan_retention))
    .fetch_all(&mut *conn)
    .await?;
    let mut out: Vec<String> = rows.into_iter().filter_map(|(id,)| id).collect();
    for sql in &opts.extra_roots {
        let rows: Vec<(String,)> = sqlx::query_as(sqlx::AssertSqlSafe(sql.as_str()))
            .bind(org)
            .fetch_all(&mut *conn)
            .await
            .with_context(|| format!("retention roots: {sql}"))?;
        out.extend(rows.into_iter().map(|(id,)| id));
    }
    // A snapshot that wasn't live at the last mark, and isn't newer, may
    // reach collected packs: it doesn't become a root again.
    let kept: Vec<(String,)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "select s.id from dwfs.snapshots s join dwfs.orgs o on o.org_id = s.org_id \
          where s.org_id = $1 and s.id = any($2) and {}",
        crate::catalog::RETAINED
    )))
    .bind(org)
    .bind(&out)
    .fetch_all(&mut *conn)
    .await?;
    Ok(kept.into_iter().map(|(id,)| id).collect())
}

type SnapRow = (
    String,
    Option<String>,
    Uuid,
    String,
    bool,
    OffsetDateTime,
    bool,
    i64,
);

struct Snap {
    id: String,
    workspace: Uuid,
    manifest_key: String,
    ingested: bool,
    /// Committed, or first seen.
    at: OffsetDateTime,
    unreferenced: bool,
    seq: i64,
}

async fn collect_org(
    db: &Db,
    store: &dyn ObjectStore,
    opts: &GcOptions,
    org: Uuid,
) -> anyhow::Result<OrgReport> {
    let mut report = OrgReport {
        org,
        ..OrgReport::default()
    };

    // 1. The snapshot forest and what's live in it.
    let (snaps, parents, live) = {
        let mut conn = db.write().await?;
        // Taken first: whatever commits from now on counts as newer than
        // this mark (see `catalog::RETAINED`).
        let (marked_at,): (OffsetDateTime,) = sqlx::query_as("select clock_timestamp()")
            .fetch_one(&mut *conn)
            .await?;
        let rows: Vec<SnapRow> = sqlx::query_as(
            "select id, parent, workspace_id, manifest_key, manifest_ingested_at is not null, \
                        coalesce(committed_at, created_at), unreferenced_at is not null, seq \
                   from dwfs.snapshots where org_id = $1",
        )
        .bind(org)
        .fetch_all(&mut *conn)
        .await?;
        let live = roots(&mut conn, org, opts).await?;
        let ids: Vec<&str> = live.iter().map(String::as_str).collect();
        let mut tx = conn.begin().await?;
        sqlx::query("update dwfs.snapshots set live_at = $2 where org_id = $1 and id = any($3)")
            .bind(org)
            .bind(marked_at)
            .bind(&ids)
            .execute(&mut *tx)
            .await?;
        sqlx::query("update dwfs.orgs set marked_at = $2 where org_id = $1")
            .bind(org)
            .bind(marked_at)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        let mut snaps = Vec::with_capacity(rows.len());
        let mut parents = Vec::with_capacity(rows.len());
        for (id, parent, workspace, manifest_key, ingested, at, unreferenced, seq) in rows {
            parents.push(parent);
            snaps.push(Snap {
                id,
                workspace,
                manifest_key,
                ingested,
                at,
                unreferenced,
                seq,
            });
        }
        (snaps, parents, live)
    };
    let index: HashMap<&str, usize> = snaps
        .iter()
        .enumerate()
        .map(|(i, s)| (s.id.as_str(), i))
        .collect();
    let mut workspaces: Vec<Uuid> = snaps.iter().map(|s| s.workspace).collect();
    workspaces.sort();
    workspaces.dedup();
    let ws_index = |w: Uuid| workspaces.binary_search(&w).expect("workspace") as u32;
    let mut nodes: Vec<Node> = snaps
        .iter()
        .zip(&parents)
        .map(|(s, p)| Node {
            parent: p.as_deref().and_then(|p| index.get(p).copied()),
            workspace: ws_index(s.workspace),
            live: live.contains(&s.id),
            ..Node::default()
        })
        .collect();
    let needed = mark::needed(&nodes);
    report.snapshots = snaps.len();
    report.live_snapshots = nodes.iter().filter(|n| n.live).count();

    // 2. Read the manifests GC hasn't yet.
    let mut missing = Vec::new();
    for (i, s) in snaps.iter().enumerate() {
        if !needed[i] || s.ingested {
            continue;
        }
        match ingest(db, store, &s.id, &s.manifest_key).await {
            Ok(true) => report.manifests_read += 1,
            Ok(false) => missing.push(i),
            Err(e) => {
                report.errors.push(format!("snapshot {}: {e:#}", s.id));
                missing.push(i);
            }
        }
    }
    report.deletion_blocked = missing
        .iter()
        .any(|&i| snaps[i].at > ago(opts.delete_after));
    report.missing_manifests = missing.iter().map(|&i| snaps[i].id.clone()).collect();

    // 3. Mark.
    {
        let ids: Vec<&str> = snaps
            .iter()
            .zip(&needed)
            .filter(|(_, n)| **n)
            .map(|(s, _)| s.id.as_str())
            .collect();
        let mut conn = db.read().await?;
        let rows: Vec<(String, Vec<u8>, i64)> = sqlx::query_as(
            "select snapshot_id, id, refs from dwfs.manifest_entries where snapshot_id = any($1)",
        )
        .bind(&ids)
        .fetch_all(&mut *conn)
        .await?;
        for (snap, id, refs) in rows {
            let (Some(&i), Some(id)) = (index.get(snap.as_str()), ObjectId::from_slice(&id)) else {
                continue;
            };
            nodes[i].changes.push((id, refs));
        }
    }
    let marks = mark::mark(&nodes);
    report.live_objects = marks.len();

    // Live bytes per pack, and per workspace.
    let locations: Vec<(Vec<u8>, String, i32)> = {
        let mut conn = db.read().await?;
        sqlx::query_as("select id, pack_id, len from dwfs.locations where org_id = $1")
            .bind(org)
            .fetch_all(&mut *conn)
            .await?
    };
    let mut live_bytes: HashMap<String, i64> = HashMap::new();
    let mut live_entries: HashMap<String, Vec<ObjectId>> = HashMap::new();
    let mut referenced = vec![0i64; workspaces.len()];
    let mut exclusive = vec![0i64; workspaces.len()];
    let mut org_referenced = 0i64;
    let mut located = 0usize;
    for (id, pack, len) in &locations {
        let Some(oid) = ObjectId::from_slice(id) else {
            continue;
        };
        let Some(ws) = marks.get(&oid) else {
            continue;
        };
        located += 1;
        let len = i64::from(*len);
        *live_bytes.entry(pack.clone()).or_default() += len;
        live_entries.entry(pack.clone()).or_default().push(oid);
        org_referenced += len;
        for &w in ws {
            referenced[w as usize] += len;
        }
        if let [w] = ws.as_slice() {
            exclusive[*w as usize] += len;
        }
    }
    report.unlocated_objects = marks.len() - located;

    // 4. Packs: sizes from the store, live bytes from the mark.
    let listed: HashMap<String, (u64, OffsetDateTime)> = list_bounded(
        store,
        &format!("o/{org}/packs/"),
        EnumerationBudget::default(),
    )
    .await
    .context("listing packs")?
    .into_iter()
    .filter_map(|m| match crate::ids::parse_key(&m.key) {
        Some(crate::ids::Key::Pack(_, p)) => Some((p.to_string(), (m.size, m.last_modified))),
        _ => None,
    })
    .collect();
    let packs: Vec<(String, i64, String)> = {
        let mut conn = db.read().await?;
        sqlx::query_as("select id, size, state from dwfs.packs where org_id = $1")
            .bind(org)
            .fetch_all(&mut *conn)
            .await?
    };
    let known: HashSet<&str> = packs.iter().map(|(id, _, _)| id.as_str()).collect();
    report.unknown_packs = listed
        .keys()
        .filter(|k| !known.contains(k.as_str()))
        .count();
    {
        let ids: Vec<&str> = packs.iter().map(|(id, _, _)| id.as_str()).collect();
        let live: Vec<i64> = ids
            .iter()
            .map(|id| live_bytes.get(*id).copied().unwrap_or(0))
            .collect();
        let sizes: Vec<i64> = packs
            .iter()
            .map(|(id, size, _)| listed.get(id).map_or(*size, |(s, _)| *s as i64))
            .collect();
        let mut conn = db.write().await?;
        sqlx::query(
            "update dwfs.packs p set live_bytes = v.live, size = v.size \
               from unnest($2::text[], $3::int8[], $4::int8[]) as v(id, live, size) \
              where p.org_id = $1 and p.id = v.id",
        )
        .bind(org)
        .bind(&ids)
        .bind(&live)
        .bind(&sizes)
        .execute(&mut *conn)
        .await?;
    }

    // 5. Repack sparse and small packs.
    if let Some(policy) = &opts.repack {
        let candidates: Vec<repack::PackStat> = {
            let mut conn = db.read().await?;
            let rows: Vec<(String, i64, i64, OffsetDateTime)> = sqlx::query_as(
                "select id, size, live_bytes, written_at from dwfs.packs \
                  where org_id = $1 and state = 'live' and live_bytes > 0",
            )
            .bind(org)
            .fetch_all(&mut *conn)
            .await?;
            rows.into_iter()
                .filter_map(|(id, size, live, written_at)| {
                    Some(repack::PackStat {
                        id: id.parse().ok()?,
                        size: size as u64,
                        live_bytes: live as u64,
                        written_at,
                    })
                })
                .collect()
        };
        for group in repack::plan(policy, &candidates) {
            match repack::run(db, store, org, &group, &live_entries).await {
                Ok(Some(done)) => report.repacked.push(done),
                Ok(None) => {}
                Err(e) => report.errors.push(format!("repack: {e:#}")),
            }
        }
    }

    // 6. Revive what's referenced again; tombstone what isn't.
    {
        let mut conn = db.write().await?;
        report.revived = sqlx::query(
            "update dwfs.packs set state = 'live', state_changed_at = now() \
              where org_id = $1 and state in ('tombstoned', 'superseded') and live_bytes > 0",
        )
        .bind(org)
        .execute(&mut *conn)
        .await?
        .rows_affected() as usize;
        let recent = ago(opts.grace);
        let fresh: Vec<&str> = listed
            .iter()
            .filter(|(_, (_, at))| *at > recent)
            .map(|(id, _)| id.as_str())
            .collect();
        let rows: Vec<(String,)> = sqlx::query_as(
            "update dwfs.packs set state = 'tombstoned', state_changed_at = now() \
              where org_id = $1 and state = 'live' and live_bytes = 0 \
                and written_at < now() - make_interval(secs => $2) and not (id = any($3)) \
             returning id",
        )
        .bind(org)
        .bind(secs(opts.grace))
        .bind(&fresh)
        .fetch_all(&mut *conn)
        .await?;
        report.tombstoned = rows.into_iter().map(|(id,)| id).collect();
    }

    // 7. Delete packs past delete_after: claim, delete the object, drop the row.
    if !report.deletion_blocked {
        let due: Vec<(String,)> = {
            let mut conn = db.read().await?;
            sqlx::query_as(
                "select id from dwfs.packs where org_id = $1 and live_bytes = 0 \
                   and ((state in ('tombstoned', 'superseded') \
                         and state_changed_at < now() - make_interval(secs => $2)) \
                        or state = 'deleting')",
            )
            .bind(org)
            .bind(secs(opts.delete_after))
            .fetch_all(&mut *conn)
            .await?
        };
        for (id,) in due {
            match delete_pack(db, store, org, &id, opts.delete_after).await {
                Ok(true) => report.deleted_packs.push(id),
                Ok(false) => {}
                Err(e) => report.errors.push(format!("pack {id}: {e:#}")),
            }
        }
    }

    // 8. Snapshots nothing needs: noted now, deleted after delete_after.
    {
        let mut conn = db.write().await?;
        let (gone, back): (Vec<&str>, Vec<&str>) = {
            let mut gone = Vec::new();
            let mut back = Vec::new();
            for (s, &n) in snaps.iter().zip(&needed) {
                if !n && !s.unreferenced {
                    gone.push(s.id.as_str());
                } else if n && s.unreferenced {
                    back.push(s.id.as_str());
                }
            }
            (gone, back)
        };
        sqlx::query("update dwfs.snapshots set unreferenced_at = now() where id = any($1) and unreferenced_at is null")
            .bind(&gone)
            .execute(&mut *conn)
            .await?;
        sqlx::query("update dwfs.snapshots set unreferenced_at = null where id = any($1)")
            .bind(&back)
            .execute(&mut *conn)
            .await?;
    }
    if !report.deletion_blocked {
        let mut due: Vec<&Snap> = snaps
            .iter()
            .zip(&needed)
            .filter(|(s, n)| !**n && s.unreferenced)
            .map(|(s, _)| s)
            .collect();
        // Children before parents.
        due.sort_by_key(|s| std::cmp::Reverse(s.seq));
        for s in due {
            match delete_snapshot(db, store, s, opts.delete_after).await {
                Ok(true) => report.deleted_snapshots.push(s.id.clone()),
                Ok(false) => {}
                Err(e) => report.errors.push(format!("snapshot {}: {e:#}", s.id)),
            }
        }
    }

    // 9. Usage, and old lease rows.
    {
        let mut conn = db.write().await?;
        let (tombstoned,): (i64,) = sqlx::query_as(
            "select coalesce(sum(size), 0)::int8 from dwfs.packs \
              where org_id = $1 and state in ('tombstoned', 'superseded', 'deleting')",
        )
        .bind(org)
        .fetch_one(&mut *conn)
        .await?;
        let all: Vec<(Uuid,)> = sqlx::query_as("select id from dwfs.workspaces where org_id = $1")
            .bind(org)
            .fetch_all(&mut *conn)
            .await?;
        let mut ws_ids: Vec<Option<Uuid>> = Vec::new();
        let mut refs = Vec::new();
        let mut excl = Vec::new();
        let mut tomb = Vec::new();
        for (w,) in all {
            let (r, e) = workspaces
                .binary_search(&w)
                .map_or((0, 0), |i| (referenced[i], exclusive[i]));
            ws_ids.push(Some(w));
            refs.push(r);
            excl.push(e);
            tomb.push(0i64);
        }
        ws_ids.push(None);
        refs.push(org_referenced);
        excl.push(org_referenced);
        tomb.push(tombstoned);
        sqlx::query(
            "insert into dwfs.usage (org_id, workspace_id, referenced_bytes, exclusive_bytes, tombstoned_bytes) \
             select $1, * from unnest($2::uuid[], $3::int8[], $4::int8[], $5::int8[]) \
             on conflict (org_id, workspace_id) do update set \
                 referenced_bytes = excluded.referenced_bytes, exclusive_bytes = excluded.exclusive_bytes, \
                 tombstoned_bytes = excluded.tombstoned_bytes, computed_at = now()",
        )
        .bind(org)
        .bind(&ws_ids)
        .bind(&refs)
        .bind(&excl)
        .bind(&tomb)
        .execute(&mut *conn)
        .await?;
        sqlx::query(
            "delete from dwfs.leases where org_id = $1 \
               and (released_at < now() - interval '1 day' \
                    or expires_at < now() - make_interval(secs => $2))",
        )
        .bind(org)
        .bind(secs(opts.delete_after))
        .execute(&mut *conn)
        .await?;
    }
    Ok(report)
}

/// Read a snapshot's ref manifest from the store into the catalog. False when
/// the object isn't there (yet).
pub(crate) async fn ingest(
    db: &Db,
    store: &dyn ObjectStore,
    id: &str,
    key: &str,
) -> anyhow::Result<bool> {
    let Some(bytes) = store.get_limited(key, SNAPSHOT_WIRE_MAX).await? else {
        return Ok(false);
    };
    let obj = SnapshotObject::decode(&bytes)?;
    anyhow::ensure!(
        obj.id().as_str() == id,
        "{key} holds snapshot {}, not {id}",
        obj.id()
    );
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    insert_manifest(&mut tx, &obj).await?;
    sqlx::query("update dwfs.snapshots set manifest_ingested_at = now() where id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(true)
}

/// A ref manifest into `dwfs.manifest_entries`.
pub(crate) async fn insert_manifest(
    conn: &mut PgConnection,
    obj: &SnapshotObject,
) -> sqlx::Result<()> {
    let ids: Vec<Vec<u8>> = obj.changes.iter().map(|c| c.id.0.to_vec()).collect();
    let refs: Vec<i64> = obj.changes.iter().map(|c| c.refs).collect();
    sqlx::query(
        "insert into dwfs.manifest_entries (snapshot_id, id, refs) \
         select $1, * from unnest($2::bytea[], $3::int8[]) on conflict do nothing",
    )
    .bind(obj.id().as_str())
    .bind(&ids)
    .bind(&refs)
    .execute(conn)
    .await?;
    Ok(())
}

/// Phase two (§13.12 step 4): claim the pack (`deleting`), so a revival or a
/// re-upload can't race it, delete the object, then the row and its
/// locations.
async fn delete_pack(
    db: &Db,
    store: &dyn ObjectStore,
    org: Uuid,
    id: &str,
    delete_after: Duration,
) -> anyhow::Result<bool> {
    let pack: PackId = id.parse().map_err(anyhow::Error::msg)?;
    {
        let mut conn = db.write().await?;
        let claimed: Option<(String,)> = sqlx::query_as(
            "update dwfs.packs set state = 'deleting', state_changed_at = now() \
              where org_id = $1 and id = $2 and live_bytes = 0 \
                and (state = 'deleting' or (state in ('tombstoned', 'superseded') \
                     and state_changed_at < now() - make_interval(secs => $3))) \
             returning id",
        )
        .bind(org)
        .bind(id)
        .bind(secs(delete_after))
        .fetch_optional(&mut *conn)
        .await?;
        if claimed.is_none() {
            return Ok(false);
        }
    }
    store.delete(&pack_key(org, &pack)).await?;
    let mut conn = db.write().await?;
    sqlx::query("delete from dwfs.packs where org_id = $1 and id = $2 and state = 'deleting'")
        .bind(org)
        .bind(id)
        .execute(&mut *conn)
        .await?;
    tracing::info!(%org, pack = id, "deleted pack");
    Ok(true)
}

/// The row goes first: if something still references it (a thread's link),
/// the delete fails and the object stays.
async fn delete_snapshot(
    db: &Db,
    store: &dyn ObjectStore,
    s: &Snap,
    delete_after: Duration,
) -> anyhow::Result<bool> {
    let _: SnapshotId = s.id.parse().map_err(anyhow::Error::msg)?;
    {
        let mut conn = db.write().await?;
        let deleted = sqlx::query(
            "delete from dwfs.snapshots where id = $1 \
               and unreferenced_at < now() - make_interval(secs => $2)",
        )
        .bind(&s.id)
        .bind(secs(delete_after))
        .execute(&mut *conn)
        .await;
        match deleted {
            Ok(r) if r.rows_affected() == 0 => return Ok(false),
            Ok(_) => {}
            Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some("23503") => {
                tracing::warn!(snapshot = s.id, error = %e, "unreferenced snapshot is still referenced");
                return Ok(false);
            }
            Err(e) => return Err(e.into()),
        }
    }
    store.delete(&s.manifest_key).await?;
    Ok(true)
}
