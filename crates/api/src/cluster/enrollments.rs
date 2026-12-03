//! Invites and recovery links (§18.3): how a new user gets a device, and how
//! one who lost theirs gets another. Each is a single-use, expiring link
//! (`anastro://enroll#…`) carrying a key the issuer's client made; the
//! cluster keeps only its public half. The key reaches the cluster like a
//! device's (relays and nodes admit it while it's live), says what it's for,
//! and redeems itself: the holder's own device key becomes the user's.

use anastro_api_types::credentials::{
    CreateInvite, CreateRecoveryLink, Invite, OperatorRecovered, OperatorRecovery,
    RECOVERY_CONTEXT, RecoveryClaims, RecoveryLink,
};
use anastro_api_types::{Device, Problem, RedeemEnrollment};
use anastro_db::enrollments::{self, Enrollment, Redeem};
use anastro_iroh_transport::{EndpointId, Peer};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::auth::{client_nodes, device_info, device_name, from_json, to_json};
use super::db;
use crate::auth::{Access, Principal, Resource};
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_invites, create_invite))
        .routes(routes!(revoke_invite))
        .routes(routes!(create_recovery_link))
        .routes(routes!(operator_recovery))
        .routes(routes!(redeem_enrollment))
}

/// A link's key: an iroh endpoint ID, not already anyone's.
fn link_key(endpoint_id: &str) -> Result<String, ApiError> {
    let id: EndpointId = endpoint_id.parse().map_err(|_| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "endpoint_id is not an iroh endpoint ID",
        )
    })?;
    Ok(id.to_string())
}

fn key_taken() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "that key is a device's, a node's or another link's: make a new one",
    )
}

fn email(email: &str) -> Result<String, ApiError> {
    let e = email.trim().to_ascii_lowercase();
    let ok = e.len() <= 254
        && e.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty()
                && domain.contains('.')
                && !domain.contains('@')
                && !e.chars().any(|c| c.is_whitespace() || c.is_control())
        });
    if !ok {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "not an email address",
        ));
    }
    Ok(e)
}

fn invite_body(e: Enrollment) -> Invite {
    Invite {
        id: e.id,
        email: e.email.unwrap_or_default(),
        role: e.org_role.unwrap_or_default(),
        project: e.project_id,
        project_role: e.project_role,
        created_at: e.created_at,
        expires_at: e.expires_at,
        nodes: Vec::new(),
    }
}

/// Invite someone by email to the org, and optionally a project in it, with
/// the key the inviter's client put in the link it makes. A sensitive action.
#[utoipa::path(
    post,
    path = "/v1/orgs/{org}/invites",
    tag = "orgs",
    operation_id = "create_invite",
    extensions(
        ("x-roles" = json!(["org:admin"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(("org" = String, Path, description = "The org's ID or name")),
    request_body = CreateInvite,
    responses(
        (status = 201, body = Invite),
        (status = 400, body = Problem),
        (status = 409, description = "A user has that email, or the key is taken", body = Problem),
    )
)]
async fn create_invite(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(org): Extension<Resource>,
    Extension(access): Extension<Access>,
    Json(req): Json<CreateInvite>,
) -> Result<(StatusCode, Json<Invite>), ApiError> {
    let by = principal
        .user()
        .ok_or_else(|| ApiError::new(StatusCode::FORBIDDEN, "only users invite"))?;
    let email = email(&req.email)?;
    let key = link_key(&req.endpoint_id)?;
    let role = req.role.as_deref().unwrap_or("member");
    if !anastro_db::orgs::ORG_ROLES.contains(&role) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "role is owner, admin, member or viewer",
        ));
    }
    if role == "owner" && access.org.as_deref() != Some("owner") {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "only owners invite owners",
        ));
    }
    let db = db(&state)?;
    let personal = anastro_db::orgs::find_org(db, &org.id.to_string())
        .await?
        .is_some_and(|o| o.personal_of.is_some());
    if personal {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "a personal org has its owner only",
        ));
    }
    let project = match &req.project {
        None => None,
        Some(key) => {
            let id = enrollments::project_in_org(db, org.id, key)
                .await?
                .ok_or_else(|| {
                    ApiError::new(StatusCode::NOT_FOUND, "no such project in the org")
                })?;
            let role = req.project_role.as_deref().unwrap_or("editor");
            if !anastro_db::orgs::PROJECT_ROLES.contains(&role) {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "project_role is owner, editor or viewer",
                ));
            }
            Some((id, role))
        }
    };
    if enrollments::email_taken(db, &email).await? {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "a user has that email: add them as a member instead",
        ));
    }
    let issued = enrollments::invite(db, org.id, &email, role, project, by, &key)
        .await?
        .ok_or_else(key_taken)?;
    Ok((
        StatusCode::CREATED,
        Json(Invite {
            id: issued.id,
            email,
            role: role.to_owned(),
            project: project.map(|p| p.0),
            project_role: project.map(|p| p.1.to_owned()),
            created_at: time::OffsetDateTime::now_utc(),
            expires_at: issued.expires_at,
            nodes: client_nodes(&state).await?,
        }),
    ))
}

/// The org's pending invites.
#[utoipa::path(
    get,
    path = "/v1/orgs/{org}/invites",
    tag = "orgs",
    operation_id = "list_invites",
    extensions(
        ("x-roles" = json!(["org:admin"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(("org" = String, Path, description = "The org's ID or name")),
    responses((status = 200, body = Vec<Invite>))
)]
async fn list_invites(
    State(state): State<AppState>,
    Extension(org): Extension<Resource>,
) -> Result<Json<Vec<Invite>>, ApiError> {
    let list = enrollments::invites(db(&state)?, org.id).await?;
    Ok(Json(list.into_iter().map(invite_body).collect()))
}

/// Withdraw a pending invite.
#[utoipa::path(
    delete,
    path = "/v1/orgs/{org}/invites/{id}",
    tag = "orgs",
    operation_id = "revoke_invite",
    extensions(
        ("x-roles" = json!(["org:admin"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(
        ("org" = String, Path, description = "The org's ID or name"),
        ("id" = Uuid, Path),
    ),
    responses(
        (status = 204, description = "Withdrawn"),
        (status = 404, description = "No such pending invite", body = Problem),
    )
)]
async fn revoke_invite(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(org): Extension<Resource>,
    Path((_org, id)): Path<(String, Uuid)>,
) -> Result<StatusCode, ApiError> {
    if enrollments::revoke_invite(db(&state)?, org.id, id, &principal.subject()).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "no such pending invite",
        ))
    }
}

/// A recovery link for a user who lost every device, with the key the
/// issuer's client put in it. Only a cluster admin may issue it; organization
/// ownership grants no account recovery authority. A sensitive action.
#[utoipa::path(
    post,
    path = "/v1/users/{user}/recovery-links",
    tag = "auth",
    operation_id = "create_recovery_link",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("user" = String, Path, description = "The user's ID or name")),
    request_body = CreateRecoveryLink,
    responses(
        (status = 201, body = RecoveryLink),
        (status = 403, body = Problem),
        (status = 404, body = Problem),
        (status = 409, description = "The key is taken", body = Problem),
    )
)]
async fn create_recovery_link(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(user): Path<String>,
    Json(req): Json<CreateRecoveryLink>,
) -> Result<(StatusCode, Json<RecoveryLink>), ApiError> {
    let key = link_key(&req.endpoint_id)?;
    let by = principal
        .user()
        .ok_or_else(|| ApiError::new(StatusCode::FORBIDDEN, "only users recover users"))?;
    let db = db(&state)?;
    let (user, _) = anastro_db::orgs::find_user(db, &user)
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such user"))?;
    if !enrollments::may_recover(db, by).await? {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "only cluster admins recover a user",
        ));
    }
    let issued = enrollments::recovery(db, user, by, &key)
        .await?
        .ok_or_else(key_taken)?;
    Ok((
        StatusCode::CREATED,
        Json(RecoveryLink {
            expires_at: issued.expires_at,
            nodes: client_nodes(&state).await?,
        }),
    ))
}

/// How far a recovery request's `issued_at` may be from now.
const RECOVERY_SKEW: i64 = 300;

/// Recover a cluster admin (the first, by default) who lost every device,
/// with the operator bundle (`anastroctl cluster recover --secrets
/// secrets.age`, §18.3): the request comes over iroh from the bundle's
/// `auth/recovery_key`, which no node holds, is signed by it, recently, and
/// once, and enrolls the device it names, the one running the command.
#[utoipa::path(
    post,
    path = "/v1/auth/recovery",
    tag = "auth",
    operation_id = "operator_recovery",
    extensions(("x-roles" = json!(["public"]))),
    request_body = OperatorRecovery,
    responses(
        (status = 201, body = OperatorRecovered),
        (status = 400, body = Problem),
        (status = 401, description = "Not from and signed by the recovery key, or stale", body = Problem),
        (status = 403, description = "Not a cluster admin", body = Problem),
        (status = 409, description = "That request was used, or the device key is taken", body = Problem),
        (status = 503, description = "No recovery key here", body = Problem),
    )
)]
async fn operator_recovery(
    State(state): State<AppState>,
    peer: Option<Extension<Peer>>,
    Json(req): Json<OperatorRecovery>,
) -> Result<(StatusCode, Json<OperatorRecovered>), ApiError> {
    let refused = |m: &str| ApiError::new(StatusCode::UNAUTHORIZED, m);
    let key = state.auth.recovery_key.ok_or_else(|| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "this cluster has no auth/recovery_public_key: run `anastroctl cluster bundle init`, then `anastroctl cluster unseal`",
        )
    })?;
    if peer.map(|Extension(p)| p.0) != Some(key) {
        return Err(refused(
            "recovery comes over iroh from the bundle's recovery key: run `anastroctl cluster recover`",
        ));
    }
    let b64 = |s: &str| data_encoding::BASE64URL_NOPAD.decode(s.as_bytes()).ok();
    let claims = b64(&req.claims)
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "claims isn't base64url"))?;
    let signature: [u8; 64] = b64(&req.signature)
        .and_then(|s| s.try_into().ok())
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "signature isn't 64 bytes"))?;
    let signed = [RECOVERY_CONTEXT, &claims].concat();
    key.verify(
        &signed,
        &anastro_iroh_transport::Signature::from_bytes(&signature),
    )
    .map_err(|_| refused("that request isn't signed by this cluster's auth/recovery_key"))?;
    if let Some(pin) = state.auth.recovery_ml_dsa_key {
        let (pq_key, pq_sig) = req.pq.as_ref().map(|p| p.parts()).ok_or_else(|| {
            refused(
                "this cluster's recovery key signs with ML-DSA too, and this request has only its Ed25519 signature: recover with a newer anastroctl",
            )
        })?;
        let pq_key = anastro_pqsig::PqPublic::from_base64(pq_key)
            .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "pq.key isn't an ML-DSA-65 key"))?;
        let pq_sig = anastro_pqsig::decode_signature(pq_sig)
            .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "pq.signature isn't base64url"))?;
        pq_key.verify_pinned(&pin, &signed, &pq_sig).map_err(|_| {
            refused("that request's ML-DSA signature isn't by this cluster's recovery key")
        })?;
    }
    let claims: RecoveryClaims = serde_json::from_slice(&claims)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, format!("claims: {e}")))?;
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    if (now - claims.issued_at).abs() > RECOVERY_SKEW {
        return Err(refused(
            "that request is stale or from the future: check this machine's clock",
        ));
    }
    let device = link_key(&claims.device.endpoint_id)?;
    let name = device_name(&claims.device.name)?.to_owned();
    let db = db(&state)?;
    let (user, user_name) = match &claims.user {
        Some(key) => anastro_db::orgs::find_user(db, key).await?,
        None => enrollments::first_admin(db).await?,
    }
    .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such user"))?;
    let admin = enrollments::cluster_role(db, user).await?;
    if admin.as_deref() != Some("cluster:admin") {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "the operator bundle recovers cluster admins",
        ));
    }
    match enrollments::operator_recovery(db, claims.nonce, user, &device, &name).await? {
        enrollments::OperatorRecovery::Enrolled => {}
        enrollments::OperatorRecovery::Used => {
            return Err(ApiError::new(StatusCode::CONFLICT, "that request was used"));
        }
        enrollments::OperatorRecovery::KeyTaken => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "this device's key is enrolled already; recover from another, or make a new key",
            ));
        }
    }
    tracing::warn!(user = %user, device = %device, "operator bundle recovered a cluster admin");
    Ok((
        StatusCode::CREATED,
        Json(OperatorRecovered {
            user: user_name,
            device: Device {
                endpoint_id: device,
                name,
                approved_at: time::OffsetDateTime::now_utc(),
                expires_at: None,
                revoked_at: None,
                current: false,
                info: Default::default(),
            },
        }),
    ))
}

pub(crate) fn user_name(name: Option<&str>) -> Result<Option<String>, ApiError> {
    let Some(name) = name.map(str::trim) else {
        return Ok(None);
    };
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "user_name must be 1-64 printable characters",
        ));
    }
    // Users are found by ID or name, so a name is never an ID, in any of
    // its forms (migration 0119 refuses the same).
    if looks_like_uuid(name) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "user_name can't be a UUID",
        ));
    }
    Ok(Some(name.to_owned()))
}

/// Whether `name` is a UUID, hyphenated or not, braced or as a URN: what
/// `users_name_not_uuid` refuses, or more.
fn looks_like_uuid(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let rest = lower.strip_prefix("urn:uuid:").unwrap_or(&lower);
    let rest = rest.strip_prefix('{').unwrap_or(rest);
    let rest = rest.strip_suffix('}').unwrap_or(rest);
    let digits: Vec<char> = rest.chars().filter(|c| *c != '-').collect();
    digits.len() == 32 && digits.iter().all(char::is_ascii_hexdigit)
}

/// Redeem the invite or recovery link whose key is calling: `endpoint_id`,
/// the new device's own key, becomes its user's device (an invite's user made
/// now), and the link is spent.
#[utoipa::path(
    post,
    path = "/v1/auth/enrollments/redeem",
    tag = "auth",
    operation_id = "redeem_enrollment",
    extensions(("x-roles" = json!(["public"]))),
    request_body = RedeemEnrollment,
    responses(
        (status = 201, body = Device),
        (status = 400, body = Problem),
        (status = 403, description = "Not a link's key", body = Problem),
        (status = 404, description = "Used, expired or withdrawn", body = Problem),
        (status = 409, body = Problem),
    )
)]
async fn redeem_enrollment(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(req): Json<RedeemEnrollment>,
) -> Result<(StatusCode, Json<Device>), ApiError> {
    let Principal::Enrollment { id } = principal else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "only an invite's or recovery link's key redeems it",
        ));
    };
    let device = link_key(&req.endpoint_id)?;
    let name = device_name(&req.name)?.to_owned();
    let info = device_info(req.info)?;
    let wanted = user_name(req.user_name.as_deref())?;
    let gone = || {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "that link was used, has expired, or was withdrawn",
        )
    };
    let e: Enrollment = enrollments::get(db(&state)?, id).await?.ok_or_else(gone)?;
    match enrollments::redeem(
        db(&state)?,
        e.id,
        &device,
        &name,
        &to_json(&info),
        wanted.as_deref(),
    )
    .await?
    {
        Redeem::Enrolled(_) => {}
        Redeem::Gone => return Err(gone()),
        Redeem::NameTaken => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "that name is someone's; choose another",
            ));
        }
        Redeem::EmailTaken => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "a user has that email already",
            ));
        }
        Redeem::KeyTaken => return Err(key_taken()),
    }
    Ok((
        StatusCode::CREATED,
        Json(Device {
            endpoint_id: device,
            name,
            approved_at: time::OffsetDateTime::now_utc(),
            expires_at: None,
            revoked_at: None,
            current: false,
            info: from_json(to_json(&info)),
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::looks_like_uuid;

    #[test]
    fn user_names_arent_ids() {
        let id = uuid::Uuid::now_v7();
        for name in [
            id.to_string(),
            id.simple().to_string(),
            id.braced().to_string(),
            id.urn().to_string().to_uppercase(),
            format!("{{{id}"),
            format!("urn:uuid:{}", id.braced()),
        ] {
            assert!(looks_like_uuid(&name), "{name}");
        }
        for name in [
            "Frank Chiarulli",
            "alice@example.com",
            "0123-abc",
            &format!("x{id}"),
        ] {
            assert!(!looks_like_uuid(name), "{name}");
        }
    }
}
