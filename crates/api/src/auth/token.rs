//! Service-account tokens (§18.4): random bearer tokens, shown once and stored
//! as SHA-256 hashes, so the database never holds one that works. Each is
//! checked against its account on every request: expiry, `revoked_before`,
//! and whether the account is disabled or gone.

use anastro_db::Db;
use anastro_db::orgs::ServiceAccount;
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// Tokens start with this, so they're recognisable in a leaked log or file.
pub const PREFIX: &str = "anastro_sat_";
pub const DEFAULT_TTL: time::Duration = time::Duration::hours(1);
/// Service-account tokens last minutes to hours (§18.4).
pub const MAX_TTL: time::Duration = time::Duration::hours(24);

/// A new token: 244 random bits from two v4 UUIDs.
pub fn generate() -> String {
    let mut bytes = Vec::with_capacity(32);
    bytes.extend_from_slice(Uuid::new_v4().as_bytes());
    bytes.extend_from_slice(Uuid::new_v4().as_bytes());
    format!(
        "{PREFIX}{}",
        data_encoding::BASE32_NOPAD.encode(&bytes).to_lowercase()
    )
}

pub fn hash(token: &str) -> String {
    data_encoding::HEXLOWER.encode(&Sha256::digest(token.as_bytes()))
}

/// The live service account `token` belongs to.
pub async fn service_account(
    db: &Db,
    token: &str,
) -> Result<Option<ServiceAccount>, anastro_db::Error> {
    if !token.starts_with(PREFIX) {
        return Ok(None);
    }
    anastro_db::orgs::service_account_for_token(db, &hash(token)).await
}

/// The API-token scope for every `GET` operation.
pub const READ_SCOPE: &str = "read";

/// The principal a live API token is, narrowed by it, and its issue time.
/// A project-scoped token holds no cluster role.
pub(crate) async fn api_token(
    db: &Db,
    token: &str,
) -> Result<
    Option<(
        super::Principal,
        Option<(&'static str, time::OffsetDateTime)>,
    )>,
    anastro_db::Error,
> {
    use anastro_db::api_tokens::{self, Bearer};
    let Some(t) = api_tokens::identify(db, token).await? else {
        return Ok(None);
    };
    let grant = Some(std::sync::Arc::new(super::TokenGrant {
        id: t.id,
        projects: t.projects.clone(),
        scopes: t.scopes,
    }));
    let principal = match t.bearer {
        Bearer::User {
            id,
            name,
            cluster_role,
        } => super::Principal::User {
            id,
            name,
            cluster_role: cluster_role.filter(|_| t.projects.is_none()),
            device: format!("token:{}", t.id),
            token: grant,
        },
        Bearer::ServiceAccount(sa) => super::Principal::ServiceAccount {
            id: sa.id,
            name: sa.name,
            org: sa.org_id,
            project: sa.project_id,
            role: sa.role,
            token: grant,
            service_token: None,
        },
    };
    Ok(Some((principal, Some(("api_token", t.created_at)))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_distinct_and_prefixed() {
        let (a, b) = (generate(), generate());
        assert_ne!(a, b);
        assert!(a.starts_with(PREFIX));
        assert_eq!(hash(&a).len(), 64);
        assert_ne!(hash(&a), hash(&b));
    }
}
