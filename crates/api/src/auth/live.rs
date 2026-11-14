//! Authorization for connections that outlive their opening request.
//!
//! A [`LiveAuthorization`] keeps the exact credential and resource binding
//! established by the gate. Callers periodically check it while idle and
//! check it again before forwarding a client mutation. Database errors deny
//! access.

use std::time::Duration;

use anastro_db::api_tokens::Owner;
use anastro_db::auth::Identity;

use super::{Principal, Resource, resource};
use crate::AppState;

/// Idle transports notice revoked authority within this interval. Mutations
/// do not wait for the interval: their handlers check synchronously.
pub(crate) const RECHECK: Duration = Duration::from_millis(250);

#[derive(Clone)]
pub(crate) struct LiveAuthorization {
    app: AppState,
    principal: Principal,
    resource: Resource,
}

impl LiveAuthorization {
    pub(crate) fn new(app: &AppState, principal: &Principal, resource: Resource) -> Self {
        Self {
            app: app.clone(),
            principal: principal.clone(),
            resource,
        }
    }

    /// Whether the opening credential still belongs to the same principal
    /// and still grants `role` on the same resource binding.
    pub(crate) async fn authorized(&self, role: &str) -> bool {
        let Some(db) = self.app.db.as_ref() else {
            return false;
        };
        let Ok(true) = principal_is_current(&self.app, &self.principal).await else {
            return false;
        };
        let Ok(Some(current)) =
            resource::resolve(db, self.resource.kind, &self.resource.id.to_string()).await
        else {
            return false;
        };
        if current != self.resource {
            return false;
        }
        let Ok(access) = resource::access(db, &self.principal, &current).await else {
            return false;
        };
        access.has(role)
    }

    pub(crate) fn interval(&self) -> tokio::time::Interval {
        let mut interval = tokio::time::interval(RECHECK);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        interval
    }

    /// Complete once the connection's authority is gone. The first check is
    /// immediate, then checks continue at [`RECHECK`].
    pub(crate) async fn cancelled(&self, role: &str) {
        let mut interval = self.interval();
        loop {
            interval.tick().await;
            if !self.authorized(role).await {
                return;
            }
        }
    }
}

/// Check that the exact credential represented by `principal` has not been
/// revoked, reassigned, disabled, expired or deleted.
async fn principal_is_current(app: &AppState, principal: &Principal) -> Result<bool, sqlx::Error> {
    let db = app
        .db
        .as_ref()
        .expect("live authorization checked the database");
    match principal {
        Principal::User {
            id, device, token, ..
        } => {
            if let Some(token) = token {
                return anastro_db::api_tokens::is_live(db, token.id, Owner::User(*id)).await;
            }
            if let Some(session) = device
                .strip_prefix("session:")
                .and_then(|id| id.parse().ok())
            {
                return anastro_db::sessions::is_live(db, session, *id, app.auth.lifetimes).await;
            }
            Ok(matches!(
                anastro_db::auth::identify(db, device).await?,
                Some(Identity::User { id: current, .. }) if current == *id
            ))
        }
        Principal::ServiceAccount {
            id,
            org,
            project,
            role,
            token,
            service_token,
            ..
        } => {
            let Some(current) = anastro_db::orgs::get_service_account(db, *id).await? else {
                return Ok(false);
            };
            if current.disabled_at.is_some()
                || current.org_id != *org
                || current.project_id != *project
                || current.role != *role
            {
                return Ok(false);
            }
            match token {
                Some(token) => {
                    anastro_db::api_tokens::is_live(db, token.id, Owner::ServiceAccount(*id)).await
                }
                None => match service_token {
                    Some(hash) => Ok(anastro_db::orgs::service_account_for_token(db, hash)
                        .await?
                        .is_some_and(|account| account.id == *id)),
                    None => Ok(false),
                },
            }
        }
        Principal::Thread {
            id,
            project,
            acting_as,
            token_hash,
        } => {
            if !anastro_db::threads::token_is_live(db, *id, token_hash).await? {
                return Ok(false);
            }
            Ok(anastro_db::threads::get(db, *id)
                .await?
                .is_some_and(|thread| {
                    thread.archived_at.is_none()
                        && thread.project_id == *project
                        && thread.acting_as == *acting_as
                }))
        }
        _ => Ok(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::Kind;
    use sqlx::postgres::PgPoolOptions;
    use uuid::Uuid;

    #[tokio::test]
    async fn lookup_errors_revoke_instead_of_preserving_cached_authority() {
        let pool = PgPoolOptions::new()
            .acquire_timeout(Duration::from_millis(100))
            .connect_lazy("postgres://127.0.0.1:1/anastro")
            .unwrap();
        let app = AppState {
            db: Some(pool.into()),
            ..Default::default()
        };
        let principal = Principal::User {
            id: Uuid::new_v4(),
            name: "alice".into(),
            cluster_role: None,
            device: "unreachable-device".into(),
            token: None,
        };
        let resource = Resource {
            kind: Kind::Project,
            id: Uuid::new_v4(),
            org: Uuid::new_v4(),
            project: None,
        };
        let authorization = LiveAuthorization::new(&app, &principal, resource);
        assert!(!authorization.authorized("project:viewer").await);
    }
}
