//! Invites and recovery links (§18.3): how a new user gets a passkey, and
//! how one who lost theirs gets another. Each is a single-use, expiring
//! link (`/enroll#<token>`, the token in the fragment so it reaches no
//! server log); whoever holds it registers a passkey as that user and is
//! signed in. Tokens travel in request bodies, not paths.

use anastro_api_types::Problem;
use anastro_api_types::sessions::{
    CreateInvite, EnrollmentInfo, EnrollmentToken, FinishEnrollment, Invite, PasskeyChallenge,
    RecoveryLink, SignedIn, StartEnrollment,
};
use anastro_db::enrollments::{self, Enrollment, Use};
use anastro_db::passkeys::{self, Add, Ceremony};
use anastro_db::sessions::{self, AuthMethod};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde_json::json;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;
use webauthn_rs::prelude::{Passkey, PasskeyRegistration, RegisterPublicKeyCredential};

use super::db;
use super::passkeys::{bad, expired, internal, passkey_name, too_many, webauthn};
use super::sessions::{browser_name, leave_session, session_cookie};
use crate::auth::{Principal, Resource};
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_invites, create_invite))
        .routes(routes!(revoke_invite))
        .routes(routes!(create_recovery_link))
        .routes(routes!(get_enrollment))
        .routes(routes!(start_enrollment))
        .routes(routes!(finish_enrollment))
}

/// `/enroll#<token>`, and the full URL with a UI hostname.
fn links(state: &AppState, token: &str) -> (String, Option<String>) {
    let link = format!("/enroll#{token}");
    let url = state
        .auth
        .ui_hostname
        .as_ref()
        .map(|h| format!("https://{h}{link}"));
    (link, url)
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
        link: None,
        url: None,
    }
}

/// Invite someone by email to the org, and optionally a project in it. The
/// response's link is the invite: send it to them. A sensitive action.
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
        (status = 409, description = "A user has that email", body = Problem),
    )
)]
async fn create_invite(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(org): Extension<Resource>,
    Json(req): Json<CreateInvite>,
) -> Result<(StatusCode, Json<Invite>), ApiError> {
    let by = principal
        .user()
        .ok_or_else(|| ApiError::new(StatusCode::FORBIDDEN, "only users invite"))?;
    let email = email(&req.email)?;
    let role = req.role.as_deref().unwrap_or("member");
    if !["admin", "member", "viewer"].contains(&role) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "role is admin, member or viewer; make owners once they've joined",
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
    let issued = enrollments::invite(db, org.id, &email, role, project, by).await?;
    let (link, url) = links(&state, &issued.token);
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
            link: Some(link),
            url,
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

/// A recovery link for a user who lost every passkey and device: a cluster
/// admin's, or an owner's of a shared org they're in. A sensitive action.
#[utoipa::path(
    post,
    path = "/v1/users/{user}/recovery-links",
    tag = "auth",
    operation_id = "create_recovery_link",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("user" = String, Path, description = "The user's ID or name")),
    responses(
        (status = 201, body = RecoveryLink),
        (status = 403, body = Problem),
        (status = 404, body = Problem),
    )
)]
async fn create_recovery_link(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(user): Path<String>,
) -> Result<(StatusCode, Json<RecoveryLink>), ApiError> {
    let by = principal
        .user()
        .ok_or_else(|| ApiError::new(StatusCode::FORBIDDEN, "only users recover users"))?;
    let db = db(&state)?;
    let (user, _) = anastro_db::orgs::find_user(db, &user)
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such user"))?;
    if !enrollments::may_recover(db, by, user).await? {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "only cluster admins and owners of an org they're in recover a user",
        ));
    }
    let issued = enrollments::recovery(db, user, by).await?;
    let (link, url) = links(&state, &issued.token);
    Ok((
        StatusCode::CREATED,
        Json(RecoveryLink {
            link,
            url,
            expires_at: issued.expires_at,
        }),
    ))
}

async fn live(state: &AppState, token: &str) -> Result<Enrollment, ApiError> {
    enrollments::find(db(state)?, token).await?.ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "that link was used, has expired, or was withdrawn",
        )
    })
}

/// What a link is for, before using it.
#[utoipa::path(
    post,
    path = "/v1/auth/enrollments/lookup",
    tag = "auth",
    operation_id = "get_enrollment",
    extensions(("x-roles" = json!(["public"]))),
    request_body = EnrollmentToken,
    responses(
        (status = 200, body = EnrollmentInfo),
        (status = 404, body = Problem),
    )
)]
async fn get_enrollment(
    State(state): State<AppState>,
    Json(req): Json<EnrollmentToken>,
) -> Result<Json<EnrollmentInfo>, ApiError> {
    let e = live(&state, &req.token).await?;
    Ok(Json(EnrollmentInfo {
        kind: e.kind,
        email: e.email,
        org: e.org_name,
        role: e.org_role,
        project: e.project_name,
        project_role: e.project_role,
        user: e.user_name,
        expires_at: e.expires_at,
    }))
}

fn user_name(name: Option<&str>) -> Result<Option<String>, ApiError> {
    let Some(name) = name.map(str::trim) else {
        return Ok(None);
    };
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "user_name must be 1-64 printable characters",
        ));
    }
    Ok(Some(name.to_owned()))
}

/// Start registering a passkey with a link.
#[utoipa::path(
    post,
    path = "/v1/auth/enrollments/passkeys",
    tag = "auth",
    operation_id = "start_enrollment",
    extensions(("x-roles" = json!(["public"]))),
    request_body = StartEnrollment,
    responses(
        (status = 200, body = PasskeyChallenge),
        (status = 404, body = Problem),
        (status = 409, description = "That name is taken", body = Problem),
    )
)]
async fn start_enrollment(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<StartEnrollment>,
) -> Result<Json<PasskeyChallenge>, ApiError> {
    let e = live(&state, &req.token).await?;
    let (origin, wa) = webauthn(&state, &headers)?;
    let db = db(&state)?;
    let wanted = user_name(req.user_name.as_deref())?;
    let name = match (&e.user_name, &wanted) {
        (Some(existing), _) => existing.clone(),
        (None, Some(w)) => w.clone(),
        (None, None) => e.email.clone().unwrap_or_default(),
    };
    if e.kind == "invite" && anastro_db::orgs::find_user(db, &name).await?.is_some() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "that name is someone's; choose another",
        ));
    }
    let exclude = passkeys::list(db, e.user_id, Some(&origin.rp_id))
        .await?
        .into_iter()
        .filter_map(|p| serde_json::from_value::<Passkey>(p.passkey).ok())
        .map(|p| p.cred_id().clone())
        .collect();
    let (ccr, registration) = wa
        .start_passkey_registration(e.user_id, &name, &name, Some(exclude))
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, format!("passkeys: {e}")))?;
    let mut options = serde_json::to_value(&ccr).map_err(internal)?;
    if let Some(sel) = options["publicKey"]["authenticatorSelection"].as_object_mut() {
        sel.insert("residentKey".into(), json!("required"));
        sel.insert("requireResidentKey".into(), json!(true));
    }
    let challenge = passkeys::put_enroll_challenge(
        db,
        e.id,
        &origin.rp_id,
        serde_json::to_value(&registration).map_err(internal)?,
    )
    .await?
    .ok_or_else(too_many)?;
    Ok(Json(PasskeyChallenge { challenge, options }))
}

/// Finish: the passkey is registered, the link used up (an invite's user
/// made, in its org and project), and this browser signed in.
#[utoipa::path(
    post,
    path = "/v1/auth/enrollments/passkeys/complete",
    tag = "auth",
    operation_id = "finish_enrollment",
    extensions(("x-roles" = json!(["public"]))),
    request_body = FinishEnrollment,
    responses(
        (status = 200, body = SignedIn),
        (status = 400, description = "The credential didn't verify", body = Problem),
        (status = 404, body = Problem),
        (status = 409, body = Problem),
    )
)]
async fn finish_enrollment(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    Json(req): Json<FinishEnrollment>,
) -> Result<Response, ApiError> {
    let e = live(&state, &req.token).await?;
    let name = passkey_name(req.name.as_deref())?;
    let browser = browser_name(req.browser.as_deref())?;
    let wanted = user_name(req.user_name.as_deref())?;
    let (origin, wa) = webauthn(&state, &headers)?;
    let db = db(&state)?;
    let challenge = passkeys::take_challenge(db, req.challenge, Ceremony::Enroll)
        .await?
        .filter(|c| c.enrollment_id == Some(e.id) && c.rp_id == origin.rp_id)
        .ok_or_else(expired)?;
    let registration: PasskeyRegistration =
        serde_json::from_value(challenge.state).map_err(internal)?;
    let credential: RegisterPublicKeyCredential =
        serde_json::from_value(req.credential).map_err(bad("credential"))?;
    let passkey = wa
        .finish_passkey_registration(&credential, &registration)
        .map_err(|e| {
            ApiError::new(
                StatusCode::BAD_REQUEST,
                format!("the passkey didn't verify: {e}"),
            )
        })?;
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let user = match enrollments::use_link(&mut tx, e.id, wanted.as_deref()).await? {
        Use::User(u) if u == e.user_id => u,
        Use::NameTaken => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "that name is someone's; choose another",
            ));
        }
        Use::EmailTaken => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "a user has that email already",
            ));
        }
        _ => return Err(ApiError::new(StatusCode::NOT_FOUND, "that link is used up")),
    };
    let stored = serde_json::to_value(&passkey).map_err(internal)?;
    match passkeys::add_in(
        &mut tx,
        user,
        &origin.rp_id,
        &name,
        passkey.cred_id(),
        stored,
    )
    .await?
    {
        Add::Added(_) => {}
        Add::Duplicate => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "that passkey is registered already",
            ));
        }
        Add::UserGone => return Err(ApiError::new(StatusCode::NOT_FOUND, "no such user")),
    }
    let session = sessions::create(
        &mut tx,
        user,
        &browser,
        &format!("passkey:{name}"),
        AuthMethod::Passkey,
        state.auth.lifetimes,
    )
    .await?;
    tx.commit().await?;
    drop(conn);
    leave_session(&state, &principal).await?;
    let user_name = anastro_db::orgs::find_user(db, &user.to_string())
        .await?
        .map(|(_, n)| n)
        .unwrap_or_default();
    Ok((
        [(
            header::SET_COOKIE,
            session_cookie(&headers, &session.token, session.expires_at),
        )],
        Json(SignedIn {
            user,
            name: user_name,
        }),
    )
        .into_response())
}
