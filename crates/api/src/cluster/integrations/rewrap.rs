//! Moving org rows sealed before org keys under their org's key (§18.8):
//! each data key wrapped with the cluster's `integrations/kek` is opened and
//! wrapped again with the org's key from it, and a 1Password token's by
//! `opd`, with `onepassword/kek`'s. Ciphertexts stay as they were, so nothing
//! that compares them (an MCP server's revision, a refresh) sees a change.
//! Each row is swapped only if its wrapped key is still the one read, so any
//! number of `apid`s can run this at once, any number of times.

use anastro_db::Db;
use anastro_integrations::opd::{OpError, Token};
use anastro_integrations::seal::Sealed;
use uuid::Uuid;

use super::Integrations;
use crate::ApiError;

/// A table's org-owned sealed rows: the row's org and seal context, and
/// its wrapped key (a cluster-wrapped one is 72 bytes, an org-wrapped one
/// 73); and the swap, given the new key, the old and the context.
struct Rows {
    select: &'static str,
    update: &'static str,
}

const ROWS: &[Rows] = &[
    Rows {
        select: "select org_id, 'mcp_server:' || id, wrapped_dek from integrations.mcp_servers \
                 where octet_length(wrapped_dek) = 72",
        update: "update integrations.mcp_servers set wrapped_dek = $1 \
                 where wrapped_dek = $2 and 'mcp_server:' || id = $3",
    },
    Rows {
        select: "select s.org_id, 'mcp_client:' || c.server_id || ':' || c.redirect_uri, c.wrapped_dek \
                 from integrations.mcp_oauth_clients c join integrations.mcp_servers s on s.id = c.server_id \
                 where octet_length(c.wrapped_dek) = 72",
        update: "update integrations.mcp_oauth_clients set wrapped_dek = $1 \
                 where wrapped_dek = $2 and 'mcp_client:' || server_id || ':' || redirect_uri = $3",
    },
    Rows {
        select: "select s.org_id, 'mcp_connection:' || c.server_id || ':' || c.user_id, c.wrapped_dek \
                 from integrations.mcp_connections c join integrations.mcp_servers s on s.id = c.server_id \
                 where octet_length(c.wrapped_dek) = 72",
        update: "update integrations.mcp_connections set wrapped_dek = $1 \
                 where wrapped_dek = $2 and 'mcp_connection:' || server_id || ':' || user_id = $3",
    },
    Rows {
        select: "select s.org_id, 'mcp_state:' || t.server_id || ':' || t.user_id, t.wrapped_dek \
                 from integrations.mcp_oauth_states t join integrations.mcp_servers s on s.id = t.server_id \
                 where octet_length(t.wrapped_dek) = 72 and t.expires_at > now()",
        update: "update integrations.mcp_oauth_states set wrapped_dek = $1 \
                 where wrapped_dek = $2 and 'mcp_state:' || server_id || ':' || user_id = $3",
    },
    Rows {
        select: "select org_id, 'linear_workspace:' || id, wrapped_dek from integrations.linear_workspaces \
                 where octet_length(wrapped_dek) = 72",
        update: "update integrations.linear_workspaces set wrapped_dek = $1 \
                 where wrapped_dek = $2 and 'linear_workspace:' || id = $3",
    },
    Rows {
        select: "select p.org_id, 'git_token:' || t.id, t.wrapped_dek \
                 from integrations.git_tokens t join auth.projects p on p.id = t.project_id \
                 where octet_length(t.wrapped_dek) = 72 and t.revoked_at is null and t.expires_at > now()",
        update: "update integrations.git_tokens set wrapped_dek = $1 \
                 where wrapped_dek = $2 and 'git_token:' || id = $3",
    },
    Rows {
        select: "select c.org_id, 'secret_save:' || s.id, s.wrapped_dek \
                 from integrations.secret_saves s join integrations.op_connections c on c.id = s.connection_id \
                 where octet_length(s.wrapped_dek) = 72",
        update: "update integrations.secret_saves set wrapped_dek = $1 \
                 where wrapped_dek = $2 and 'secret_save:' || id = $3",
    },
    Rows {
        select: "select p.org_id, 'trigger:' || t.id, t.secret_dek \
                 from boards.triggers t join auth.projects p on p.id = t.project_id \
                 where octet_length(t.secret_dek) = 72",
        update: "update boards.triggers set secret_dek = $1 \
                 where secret_dek = $2 and 'trigger:' || id = $3",
    },
];

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Rewrapped {
    /// Every control-plane node reads org-sealed values; without it, the
    /// pass doesn't run.
    pub sealing: bool,
    /// Rows moved under their org's key.
    pub moved: usize,
    /// 1Password tokens still under the cluster's key: `opd` wasn't
    /// reachable. Tried again on the next pass.
    pub left: usize,
    /// Rows found this pass that don't open with this cluster's key: logged
    /// once, and skipped for as long as the process runs.
    pub unopenable: usize,
}

/// One pass over every table. Only once every node reads org-sealed values
/// (`Integrations::check_org_sealing`).
pub(super) async fn run(i: &Integrations, db: &Db) -> Result<Rewrapped, ApiError> {
    let mut out = Rewrapped {
        sealing: true,
        ..Rewrapped::default()
    };
    for rows in ROWS {
        let found: Vec<(Uuid, String, Vec<u8>)> = {
            let mut conn = db.read().await?;
            sqlx::query_as(rows.select).fetch_all(&mut *conn).await?
        };
        for (org, context, old) in found {
            if i.skipped(&context, &old) {
                continue;
            }
            let new = match i.kek.rewrap_for_org(org, &context, &old) {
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
            out.moved += sqlx::query(rows.update)
                .bind(&new)
                .bind(&old)
                .bind(&context)
                .execute(&mut *conn)
                .await?
                .rows_affected() as usize;
        }
    }
    let Some(opd) = i.opd.as_ref() else {
        return Ok(out);
    };
    let tokens: Vec<(Uuid, Uuid, String)> = {
        let mut conn = db.read().await?;
        sqlx::query_as("select id, org_id, sealed from integrations.op_connections")
            .fetch_all(&mut *conn)
            .await?
    };
    for (connection, org, sealed) in tokens {
        let context = format!("op_connection:{connection}");
        if Sealed::from_text(&sealed).is_ok_and(|s| s.org_keyed())
            || i.skipped(&context, sealed.as_bytes())
        {
            continue;
        }
        let token = Token {
            connection,
            org: Some(org),
            sealed: sealed.clone(),
        };
        match opd.rewrap(&token).await {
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
            }
            Ok(_) => {}
            Err(e @ OpError::Invalid { .. }) => {
                tracing::warn!(%connection, error = %e, "a 1Password token doesn't open; leaving it as it is");
                i.skip(&context, sealed.as_bytes());
                out.unopenable += 1;
            }
            Err(e) => {
                tracing::warn!(%connection, error = %e, "sealing a 1Password token with its org's key");
                out.left += 1;
            }
        }
    }
    Ok(out)
}
