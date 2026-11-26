//! Moving sealed integration values' data keys, leaving their ciphertexts as
//! they were, so nothing that compares them (an MCP server's revision, a
//! refresh) sees a change:
//!
//! - org rows sealed before org keys, under their org's key (§18.8), once
//!   every control-plane node reads those;
//! - every row, the cluster's (GitHub's) too, from `integrations/kek_previous`
//!   to `integrations/kek` while `apid` holds both (§8.7: `anastroctl cluster
//!   bundle rekey --integrations`);
//! - 1Password tokens, by `opd`, for either reason with `onepassword/kek`'s.
//!
//! Each row is swapped only if its wrapped key is still the one read, so any
//! number of `apid`s can run this at once, any number of times.

use anastro_db::Db;
use anastro_integrations::opd::{OpError, Rekey, Token};
use anastro_integrations::seal::{Kek, Sealed};
use uuid::Uuid;

use super::Integrations;
use crate::ApiError;

/// A table's sealed rows: the row's org (none for the cluster's own), its
/// seal context and its wrapped key (a cluster-wrapped one is 72 bytes, an
/// org-wrapped one 73), every row with `$1` (a rotation), else only the
/// cluster-wrapped ones of orgs; and the swap, given the new key, the old
/// and the context.
struct Rows {
    select: &'static str,
    update: &'static str,
}

const ROWS: &[Rows] = &[
    Rows {
        select: "select null::uuid, 'github_app', wrapped_dek from integrations.github_app where $1",
        update: "update integrations.github_app set wrapped_dek = $1 \
                 where wrapped_dek = $2 and 'github_app' = $3",
    },
    Rows {
        select: "select null::uuid, 'github_user:' || user_id, wrapped_dek \
                 from integrations.github_users where $1",
        update: "update integrations.github_users set wrapped_dek = $1 \
                 where wrapped_dek = $2 and 'github_user:' || user_id = $3",
    },
    Rows {
        select: "select org_id, 'mcp_server:' || id, wrapped_dek from integrations.mcp_servers \
                 where ($1 or octet_length(wrapped_dek) = 72)",
        update: "update integrations.mcp_servers set wrapped_dek = $1 \
                 where wrapped_dek = $2 and 'mcp_server:' || id = $3",
    },
    Rows {
        select: "select s.org_id, 'mcp_client:' || c.server_id || ':' || c.redirect_uri, c.wrapped_dek \
                 from integrations.mcp_oauth_clients c join integrations.mcp_servers s on s.id = c.server_id \
                 where ($1 or octet_length(c.wrapped_dek) = 72)",
        update: "update integrations.mcp_oauth_clients set wrapped_dek = $1 \
                 where wrapped_dek = $2 and 'mcp_client:' || server_id || ':' || redirect_uri = $3",
    },
    Rows {
        select: "select s.org_id, 'mcp_connection:' || c.server_id || ':' || c.user_id, c.wrapped_dek \
                 from integrations.mcp_connections c join integrations.mcp_servers s on s.id = c.server_id \
                 where ($1 or octet_length(c.wrapped_dek) = 72)",
        update: "update integrations.mcp_connections set wrapped_dek = $1 \
                 where wrapped_dek = $2 and 'mcp_connection:' || server_id || ':' || user_id = $3",
    },
    Rows {
        select: "select s.org_id, 'mcp_state:' || t.server_id || ':' || t.user_id, t.wrapped_dek \
                 from integrations.mcp_oauth_states t join integrations.mcp_servers s on s.id = t.server_id \
                 where ($1 or octet_length(t.wrapped_dek) = 72) and t.expires_at > now()",
        update: "update integrations.mcp_oauth_states set wrapped_dek = $1 \
                 where wrapped_dek = $2 and 'mcp_state:' || server_id || ':' || user_id = $3",
    },
    Rows {
        select: "select org_id, 'linear_workspace:' || id, wrapped_dek from integrations.linear_workspaces \
                 where ($1 or octet_length(wrapped_dek) = 72)",
        update: "update integrations.linear_workspaces set wrapped_dek = $1 \
                 where wrapped_dek = $2 and 'linear_workspace:' || id = $3",
    },
    Rows {
        select: "select p.org_id, 'git_token:' || t.id, t.wrapped_dek \
                 from integrations.git_tokens t join auth.projects p on p.id = t.project_id \
                 where ($1 or octet_length(t.wrapped_dek) = 72) and t.revoked_at is null and t.expires_at > now()",
        update: "update integrations.git_tokens set wrapped_dek = $1 \
                 where wrapped_dek = $2 and 'git_token:' || id = $3",
    },
    Rows {
        select: "select c.org_id, 'secret_save:' || s.id, s.wrapped_dek \
                 from integrations.secret_saves s join integrations.op_connections c on c.id = s.connection_id \
                 where s.wrapped_dek is not null and ($1 or octet_length(s.wrapped_dek) = 72)",
        update: "update integrations.secret_saves set wrapped_dek = $1 \
                 where wrapped_dek = $2 and 'secret_save:' || id = $3",
    },
    Rows {
        select: "select p.org_id, 'trigger:' || t.id, t.secret_dek \
                 from boards.triggers t join auth.projects p on p.id = t.project_id \
                 where t.secret_dek is not null and ($1 or octet_length(t.secret_dek) = 72)",
        update: "update boards.triggers set secret_dek = $1 \
                 where secret_dek = $2 and 'trigger:' || id = $3",
    },
];

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Rewrapped {
    /// Every control-plane node reads org-sealed values: org rows move
    /// under their org's key.
    pub sealing: bool,
    /// Rows moved, under their org's key or from the previous key.
    pub moved: usize,
    /// Of those, rows moved from the previous key.
    pub from_previous: usize,
    /// 1Password tokens `opd` wasn't reachable for. Tried again on the next
    /// pass.
    pub left: usize,
    /// Rows found this pass that don't open with this cluster's keys: logged
    /// once, and skipped for as long as the process runs.
    pub unopenable: usize,
}

/// The format a row's data key should be in: an org's row under its org's
/// key once org sealing is on, or if it already is.
fn target(org: Option<Uuid>, sealing: bool, wrapped: &[u8]) -> bool {
    org.is_some() && (sealing || is_org_keyed(wrapped))
}

fn is_org_keyed(wrapped: &[u8]) -> bool {
    Sealed {
        wrapped_dek: wrapped.to_vec(),
        ciphertext: Vec::new(),
    }
    .org_keyed()
}

/// Whether a row's data key opens only with the previous key.
fn under_previous(kek: &Kek, org: Option<Uuid>, context: &str, wrapped: &[u8]) -> bool {
    kek.previous_id().is_some()
        && !kek.opens_with_current(org, context, wrapped)
        && kek
            .rewrap(org, is_org_keyed(wrapped), context, wrapped)
            .is_ok()
}

async fn rows(
    db: &Db,
    rows: &Rows,
    full: bool,
) -> Result<Vec<(Option<Uuid>, String, Vec<u8>)>, ApiError> {
    let mut conn = db.read().await?;
    Ok(sqlx::query_as(rows.select)
        .bind(full)
        .fetch_all(&mut *conn)
        .await?)
}

/// One pass over `apid`'s rows: with `sealing`, org rows under their org's
/// key; while it holds the previous key, every row under the current one.
pub(super) async fn run_rows(
    i: &Integrations,
    db: &Db,
    sealing: bool,
) -> Result<Rewrapped, ApiError> {
    let full = i.kek.previous_id().is_some();
    let mut out = Rewrapped {
        sealing,
        ..Rewrapped::default()
    };
    if !sealing && !full {
        return Ok(out);
    }
    for rows in ROWS {
        for (org, context, old) in self::rows(db, rows, full).await? {
            if i.skipped(&context, &old) {
                continue;
            }
            let previous = full && !i.kek.opens_with_current(org, &context, &old);
            let new = match i
                .kek
                .rewrap(org, target(org, sealing, &old), &context, &old)
            {
                Ok(Some(new)) => new,
                Ok(None) => continue,
                Err(_) => {
                    tracing::warn!(
                        context,
                        "a sealed integration credential doesn't open; leaving it as it is"
                    );
                    i.skip(&context, &old);
                    out.unopenable += 1;
                    continue;
                }
            };
            let mut conn = db.write().await?;
            // Changed meanwhile (resealed, or moved by another node): not ours.
            let moved = sqlx::query(rows.update)
                .bind(&new)
                .bind(&old)
                .bind(&context)
                .execute(&mut *conn)
                .await?
                .rows_affected() as usize;
            out.moved += moved;
            if previous {
                out.from_previous += moved;
            }
        }
    }
    Ok(out)
}

/// Rows whose data key opens only with the previous key: none once the
/// rotation is done. Rows neither key opens aren't counted.
pub(super) async fn rows_remaining(i: &Integrations, db: &Db) -> Result<usize, ApiError> {
    if i.kek.previous_id().is_none() {
        return Ok(0);
    }
    let mut n = 0;
    for rows in ROWS {
        for (org, context, wrapped) in self::rows(db, rows, true).await? {
            n += usize::from(under_previous(&i.kek, org, &context, &wrapped));
        }
    }
    Ok(n)
}

async fn tokens(db: &Db) -> Result<Vec<(Uuid, Uuid, String)>, ApiError> {
    let mut conn = db.read().await?;
    Ok(
        sqlx::query_as("select id, org_id, sealed from integrations.op_connections")
            .fetch_all(&mut *conn)
            .await?,
    )
}

/// One pass over 1Password tokens, by `opd`: with `sealing`, under their
/// org's key; while `opd` holds its previous key, under its current one.
pub(super) async fn run_tokens(
    i: &Integrations,
    db: &Db,
    sealing: bool,
) -> Result<Rewrapped, ApiError> {
    let mut out = Rewrapped {
        sealing,
        ..Rewrapped::default()
    };
    let Some(opd) = i.opd.as_ref() else {
        return Ok(out);
    };
    let full = match opd.keys().await {
        Ok(k) => k.previous.is_some(),
        Err(e) => {
            tracing::debug!(error = %e, "asking opd for its keys");
            false
        }
    };
    if !sealing && !full {
        return Ok(out);
    }
    for (connection, org, sealed) in tokens(db).await? {
        let context = format!("op_connection:{connection}");
        let org_keyed = Sealed::from_text(&sealed).is_ok_and(|s| s.org_keyed());
        if (org_keyed && !full) || i.skipped(&context, sealed.as_bytes()) {
            continue;
        }
        let req = Rekey {
            token: Token {
                connection,
                org: Some(org),
                sealed: sealed.clone(),
            },
            org_keyed: sealing || org_keyed,
        };
        match opd.rekey(&req).await {
            Ok(r) if r.changed => {
                let mut conn = db.write().await?;
                let moved = sqlx::query(
                    "update integrations.op_connections set sealed = $1 \
                     where id = $2 and sealed = $3",
                )
                .bind(&r.sealed)
                .bind(connection)
                .bind(&sealed)
                .execute(&mut *conn)
                .await?
                .rows_affected() as usize;
                out.moved += moved;
                if r.previous {
                    out.from_previous += moved;
                }
            }
            Ok(_) => {}
            Err(e @ OpError::Invalid { .. }) => {
                tracing::warn!(%connection, error = %e, "a 1Password token doesn't open; leaving it as it is");
                i.skip(&context, sealed.as_bytes());
                out.unopenable += 1;
            }
            Err(e) => {
                tracing::warn!(%connection, error = %e, "sealing a 1Password token with opd's key");
                out.left += 1;
            }
        }
    }
    Ok(out)
}

/// 1Password tokens whose data key opens only with `opd`'s previous key, or
/// that it couldn't be asked about.
pub(super) async fn tokens_remaining(i: &Integrations, db: &Db) -> Result<usize, ApiError> {
    let Some(opd) = i.opd.as_ref() else {
        return Ok(0);
    };
    let mut n = 0;
    for (connection, org, sealed) in tokens(db).await? {
        let req = Rekey {
            token: Token {
                connection,
                org: Some(org),
                sealed: sealed.clone(),
            },
            org_keyed: Sealed::from_text(&sealed).is_ok_and(|s| s.org_keyed()),
        };
        match opd.rekey(&req).await {
            Ok(r) => n += usize::from(r.previous),
            Err(OpError::Invalid { .. }) => {}
            Err(_) => n += 1,
        }
    }
    Ok(n)
}

/// Both passes, added up.
pub(super) async fn run(i: &Integrations, db: &Db, sealing: bool) -> Result<Rewrapped, ApiError> {
    let a = run_rows(i, db, sealing).await?;
    let b = run_tokens(i, db, sealing).await?;
    Ok(Rewrapped {
        sealing,
        moved: a.moved + b.moved,
        from_previous: a.from_previous + b.from_previous,
        left: a.left + b.left,
        unopenable: a.unopenable + b.unopenable,
    })
}
