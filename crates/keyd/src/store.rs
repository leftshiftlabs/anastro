//! `keyd.org_keks` (migration 0009).

use anastro_agent_proto::dwfs_key::KeyKind;
use anastro_db::Db;
use uuid::Uuid;

pub enum Kek {
    Sealed {
        sealed: Vec<u8>,
        root_key_id: Vec<u8>,
    },
    Shredded,
    Missing,
}

pub async fn kek(db: &Db, org: Uuid) -> Result<Kek, sqlx::Error> {
    let mut conn = db.read().await?;
    let row: Option<(Option<Vec<u8>>, Vec<u8>)> =
        sqlx::query_as("select sealed, root_key_id from keyd.org_keks where org_id = $1")
            .bind(org)
            .fetch_optional(&mut *conn)
            .await?;
    Ok(match row {
        None => Kek::Missing,
        Some((None, _)) => Kek::Shredded,
        Some((Some(sealed), root_key_id)) => Kek::Sealed {
            sealed,
            root_key_id,
        },
    })
}

pub enum Created {
    New,
    Exists,
    NoOrg,
}

/// Store a new org's KEK, unless another `keyd` got there first.
pub async fn create(
    db: &Db,
    org: Uuid,
    sealed: &[u8],
    root_key_id: &[u8],
) -> Result<Created, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let result = sqlx::query(
        "insert into keyd.org_keks (org_id, sealed, root_key_id) values ($1, $2, $3)
         on conflict (org_id) do nothing",
    )
    .bind(org)
    .bind(sealed)
    .bind(root_key_id)
    .execute(&mut *tx)
    .await;
    let created = match result {
        Ok(r) if r.rows_affected() == 1 => {
            anastro_db::emit_event(
                &mut *tx,
                "key.kek_created",
                &format!("org:{org}"),
                serde_json::json!({}),
            )
            .await?;
            Created::New
        }
        Ok(_) => Created::Exists,
        Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some("23503") => {
            return Ok(Created::NoOrg);
        }
        Err(e) => return Err(e),
    };
    tx.commit().await?;
    Ok(created)
}

/// Destroy an org's KEK for good. False if it had none.
pub async fn shred(db: &Db, org: Uuid) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let done = sqlx::query(
        "update keyd.org_keks set sealed = null, shredded_at = now()
          where org_id = $1 and shredded_at is null",
    )
    .bind(org)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    if done {
        sqlx::query("update dwfs.grants set revoked_at = now(), generation = generation + 1 where workspace_id in (select id from dwfs.workspaces where org_id = $1)").bind(org).execute(&mut *tx).await?;
        sqlx::query("update dwfs.leases set released_at = now(), expires_at = least(expires_at, now()) where org_id = $1 and released_at is null").bind(org).execute(&mut *tx).await?;
        sqlx::query("update dwfs.branches set epoch = epoch + 1 where workspace_id in (select id from dwfs.workspaces where org_id = $1)").bind(org).execute(&mut *tx).await?;
        anastro_db::emit_event(
            &mut *tx,
            "key.kek_shredded",
            &format!("org:{org}"),
            serde_json::json!({}),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(done)
}

/// Orgs that don't have a KEK yet (and never had one).
pub async fn orgs_without_kek(db: &Db) -> Result<Vec<Uuid>, sqlx::Error> {
    let mut conn = db.read().await?;
    let rows: Vec<(Uuid,)> = sqlx::query_as(
        "select o.id from auth.orgs o
          where not exists (select from keyd.org_keks k where k.org_id = o.id)",
    )
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows.into_iter().map(|(id,)| id).collect())
}

/// DWFS orgs without a wrapped OCK, and lineages (with their org) without a
/// wrapped LMK, that aren't shredded: the catalog's key columns keyd fills
/// (§13.9).
pub async fn missing_keys(db: &Db) -> Result<(Vec<Uuid>, Vec<(Uuid, Uuid)>), sqlx::Error> {
    let mut conn = db.read().await?;
    let orgs: Vec<(Uuid,)> = sqlx::query_as(
        "select o.org_id from dwfs.orgs o join keyd.org_keks k on k.org_id = o.org_id
          where o.wrapped_ock is null and k.sealed is not null",
    )
    .fetch_all(&mut *conn)
    .await?;
    let lineages: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "select l.org_id, l.id from dwfs.lineages l join keyd.org_keks k on k.org_id = l.org_id
          where l.wrapped_lmk is null and k.sealed is not null",
    )
    .fetch_all(&mut *conn)
    .await?;
    Ok((orgs.into_iter().map(|(o,)| o).collect(), lineages))
}

/// Fill a key column, unless another `keyd` got there first.
pub async fn store_wrapped(
    db: &Db,
    kind: KeyKind,
    id: Uuid,
    sealed: &[u8],
) -> Result<(), sqlx::Error> {
    let sql = match kind {
        KeyKind::Ock => {
            "update dwfs.orgs set wrapped_ock = $2 where org_id = $1 and wrapped_ock is null"
        }
        KeyKind::Lmk => {
            "update dwfs.lineages set wrapped_lmk = $2 where id = $1 and wrapped_lmk is null"
        }
    };
    let mut conn = db.write().await?;
    sqlx::query(sql)
        .bind(id)
        .bind(sealed)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Every unwrap is recorded, with the lease and the runner (§13.13).
pub async fn log_unwrap(db: &Db, org: Uuid, payload: serde_json::Value) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    anastro_db::emit_event(&mut *conn, "key.unwrapped", &format!("org:{org}"), payload).await?;
    Ok(())
}
