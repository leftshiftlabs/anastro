//! API keys (§18.2, §18.4): an enrolled endpoint that acts as its owner, a
//! user or a service account, narrowed to some projects and operations.

use anastro_db::Db;
use anastro_db::api_keys::{self, Holder};
use uuid::Uuid;

/// The API-key scope for every `GET` operation.
pub const READ_SCOPE: &str = "read";

/// The principal live key `id` is, narrowed by it. A project-scoped key
/// holds no cluster role.
pub(crate) async fn principal(
    db: &Db,
    id: Uuid,
) -> Result<Option<super::Principal>, anastro_db::Error> {
    let Some(k) = api_keys::identify(db, id).await? else {
        return Ok(None);
    };
    let grant = Some(std::sync::Arc::new(super::KeyGrant {
        id: k.id,
        projects: k.projects.clone(),
        scopes: k.scopes,
    }));
    Ok(Some(match k.holder {
        Holder::User {
            id,
            name,
            cluster_role,
        } => super::Principal::User {
            id,
            name,
            cluster_role: cluster_role.filter(|_| k.projects.is_none()),
            device: format!("key:{}", k.endpoint_id),
            key: grant,
        },
        Holder::ServiceAccount(sa) => super::Principal::ServiceAccount {
            id: sa.id,
            name: sa.name,
            org: sa.org_id,
            project: sa.project_id,
            role: sa.role,
            key: grant,
        },
    }))
}
