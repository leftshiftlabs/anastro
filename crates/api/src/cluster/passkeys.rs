//! Passkeys (§18.2): registered by a signed-in user, from a web session or a
//! device; used to sign in (discoverable credentials, no username) and to
//! re-authenticate a web session for sensitive actions.

use anastro_api_types::Problem;
use anastro_api_types::sessions::{
    Passkey as PasskeyInfo, PasskeyChallenge, RegisterPasskey, RenamePasskey, SignedIn, UsePasskey,
};
use anastro_db::passkeys::{self, Add, Ceremony};
use anastro_db::sessions::{self, AuthMethod};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde_json::json;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;
use webauthn_rs::Webauthn;
use webauthn_rs::prelude::{
    DiscoverableAuthentication, Passkey, PasskeyRegistration, PublicKeyCredential,
    RegisterPublicKeyCredential,
};

use super::db;
use super::sessions::{browser_name, leave_session, session_cookie};
use crate::auth::Principal;
use crate::auth::admission::FlowSource;
use crate::auth::web::UiOrigin;
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_passkeys, finish_passkey_registration))
        .routes(routes!(start_passkey_registration))
        .routes(routes!(rename_passkey, remove_passkey))
        .routes(routes!(start_passkey_sign_in))
        .routes(routes!(finish_passkey_sign_in))
        .routes(routes!(start_passkey_reauth))
        .routes(routes!(finish_passkey_reauth))
}

fn user(principal: &Principal) -> Result<(Uuid, &str), ApiError> {
    match principal {
        Principal::User { id, name, .. } => Ok((*id, name)),
        _ => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "only users have passkeys",
        )),
    }
}

pub(super) fn bad(what: &str) -> impl Fn(serde_json::Error) -> ApiError + '_ {
    move |e| ApiError::new(StatusCode::BAD_REQUEST, format!("{what}: {e}"))
}

pub(super) fn internal(e: serde_json::Error) -> ApiError {
    tracing::error!(error = %e, "passkey state");
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "passkey state unusable")
}

pub(super) fn too_many() -> ApiError {
    ApiError::new(
        StatusCode::TOO_MANY_REQUESTS,
        "too many passkey ceremonies in progress; try again later",
    )
}

pub(super) fn expired() -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        "no such passkey challenge: it expired or was used; start again",
    )
}

fn refused() -> ApiError {
    ApiError::new(StatusCode::UNAUTHORIZED, "that passkey didn't sign you in")
}

pub(super) fn passkey_name(name: Option<&str>) -> Result<String, ApiError> {
    let name = name.map(str::trim).unwrap_or("passkey");
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "name must be 1-64 printable characters",
        ));
    }
    Ok(name.to_owned())
}

fn info(p: anastro_db::passkeys::Passkey) -> PasskeyInfo {
    PasskeyInfo {
        id: p.id,
        name: p.name,
        rp_id: p.rp_id,
        created_at: p.created_at,
        last_used_at: p.last_used_at,
    }
}

pub(super) fn webauthn(
    state: &AppState,
    headers: &HeaderMap,
    principal: &Principal,
) -> Result<(UiOrigin, Webauthn), ApiError> {
    let origin = state
        .auth
        .origin_for(headers, principal.trusted_local_ui())?;
    let wa = state.auth.webauthn(&origin)?;
    Ok((origin, wa))
}

/// Your passkeys.
#[utoipa::path(
    get,
    path = "/v1/auth/passkeys",
    tag = "auth",
    operation_id = "list_passkeys",
    extensions(("x-roles" = json!(["authenticated"]))),
    responses((status = 200, body = Vec<PasskeyInfo>))
)]
async fn list_passkeys(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<Vec<PasskeyInfo>>, ApiError> {
    let (id, _) = user(&principal)?;
    let list = passkeys::list(db(&state)?, id, None).await?;
    Ok(Json(list.into_iter().map(info).collect()))
}

/// Start registering a passkey for yourself at this UI's hostname. Needs a
/// recent sign-in of any kind (§18.2); a device always has one.
#[utoipa::path(
    post,
    path = "/v1/auth/passkeys/registrations",
    tag = "auth",
    operation_id = "start_passkey_registration",
    extensions(("x-roles" = json!(["authenticated"]))),
    responses(
        (status = 200, body = PasskeyChallenge),
        (status = 400, description = "Not at the UI's hostname or localhost", body = Problem),
        (status = 403, body = Problem),
    )
)]
async fn start_passkey_registration(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(source): Extension<FlowSource>,
    headers: HeaderMap,
) -> Result<Json<PasskeyChallenge>, ApiError> {
    let (id, name) = user(&principal)?;
    let (origin, wa) = webauthn(&state, &headers, &principal)?;
    let db = db(&state)?;
    let exclude = passkeys::list(db, id, Some(&origin.rp_id))
        .await?
        .into_iter()
        .filter_map(|p| serde_json::from_value::<Passkey>(p.passkey).ok())
        .map(|p| p.cred_id().clone())
        .collect();
    let (ccr, registration) = wa
        .start_passkey_registration(id, name, name, Some(exclude))
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, format!("passkeys: {e}")))?;
    let mut options = serde_json::to_value(&ccr).map_err(internal)?;
    // A discoverable credential, so signing in needs no username.
    if let Some(sel) = options["publicKey"]["authenticatorSelection"].as_object_mut() {
        sel.insert("residentKey".into(), json!("required"));
        sel.insert("requireResidentKey".into(), json!(true));
    }
    let challenge = passkeys::put_challenge(
        db,
        Ceremony::Register,
        Some(id),
        None,
        &origin.rp_id,
        serde_json::to_value(&registration).map_err(internal)?,
        source.0,
    )
    .await?
    .ok_or_else(too_many)?;
    Ok(Json(PasskeyChallenge { challenge, options }))
}

/// Finish registering: the browser's answer to the registration challenge.
#[utoipa::path(
    post,
    path = "/v1/auth/passkeys",
    tag = "auth",
    operation_id = "finish_passkey_registration",
    extensions(("x-roles" = json!(["authenticated"]))),
    request_body = RegisterPasskey,
    responses(
        (status = 201, body = PasskeyInfo),
        (status = 400, description = "The credential didn't verify", body = Problem),
        (status = 404, description = "No such challenge", body = Problem),
        (status = 409, description = "Registered already", body = Problem),
    )
)]
async fn finish_passkey_registration(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    Json(req): Json<RegisterPasskey>,
) -> Result<(StatusCode, Json<PasskeyInfo>), ApiError> {
    let (id, _) = user(&principal)?;
    let name = passkey_name(req.name.as_deref())?;
    let (origin, wa) = webauthn(&state, &headers, &principal)?;
    let db = db(&state)?;
    let challenge = passkeys::take_challenge(db, req.challenge, Ceremony::Register)
        .await?
        .filter(|c| c.user_id == Some(id) && c.rp_id == origin.rp_id)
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
    let stored = serde_json::to_value(&passkey).map_err(internal)?;
    match passkeys::add(db, id, &origin.rp_id, &name, passkey.cred_id(), stored).await? {
        Add::Added(pk) => {
            let p = passkeys::list(db, id, None)
                .await?
                .into_iter()
                .find(|p| p.id == pk)
                .ok_or_else(expired)?;
            Ok((StatusCode::CREATED, Json(info(p))))
        }
        Add::Duplicate => Err(ApiError::new(
            StatusCode::CONFLICT,
            "that passkey is registered already",
        )),
        Add::UserGone => Err(ApiError::new(StatusCode::FORBIDDEN, "user disabled")),
    }
}

/// Rename one of your passkeys.
#[utoipa::path(
    patch,
    path = "/v1/auth/passkeys/{id}",
    tag = "auth",
    operation_id = "rename_passkey",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path)),
    request_body = RenamePasskey,
    responses(
        (status = 204, description = "Renamed"),
        (status = 404, description = "Not one of your passkeys", body = Problem),
    )
)]
async fn rename_passkey(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Json(req): Json<RenamePasskey>,
) -> Result<StatusCode, ApiError> {
    let (user, _) = user(&principal)?;
    let name = passkey_name(Some(&req.name))?;
    if passkeys::rename(db(&state)?, user, id, &name).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "not one of your passkeys",
        ))
    }
}

/// Remove one of your passkeys. A sensitive action (§18.2).
#[utoipa::path(
    delete,
    path = "/v1/auth/passkeys/{id}",
    tag = "auth",
    operation_id = "remove_passkey",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path)),
    responses(
        (status = 204, description = "Removed"),
        (status = 404, description = "Not one of your passkeys", body = Problem),
    )
)]
async fn remove_passkey(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let (user, _) = user(&principal)?;
    if passkeys::remove(db(&state)?, user, id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "not one of your passkeys",
        ))
    }
}

/// Start signing in with a passkey: any passkey registered at this
/// hostname, which tells who you are.
#[utoipa::path(
    post,
    path = "/v1/auth/passkeys/sign-ins",
    tag = "auth",
    operation_id = "start_passkey_sign_in",
    extensions(("x-roles" = json!(["public"]))),
    responses(
        (status = 200, body = PasskeyChallenge),
        (status = 429, description = "Too many in progress", body = Problem),
    )
)]
async fn start_passkey_sign_in(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(source): Extension<FlowSource>,
    headers: HeaderMap,
) -> Result<Json<PasskeyChallenge>, ApiError> {
    let origin = state
        .auth
        .origin_for(&headers, principal.trusted_local_ui())?;
    let db = db(&state)?;
    let challenge = passkeys::reserve_sign_in(db, &origin.rp_id, source.0)
        .await?
        .ok_or_else(too_many)?;
    let generated = (|| {
        let wa = state.auth.webauthn(&origin)?;
        let (rcr, auth) = wa
            .start_discoverable_authentication()
            .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, format!("passkeys: {e}")))?;
        let mut options = serde_json::to_value(&rcr).map_err(internal)?;
        // A button press, not autofill.
        if let Some(o) = options.as_object_mut() {
            o.remove("mediation");
        }
        Ok::<_, ApiError>((options, serde_json::to_value(&auth).map_err(internal)?))
    })();
    let (options, stored) = match generated {
        Ok(generated) => generated,
        Err(error) => {
            passkeys::cancel_reservation(db, challenge).await?;
            return Err(error);
        }
    };
    if !passkeys::finish_reservation(db, challenge, stored).await? {
        return Err(too_many());
    }
    Ok(Json(PasskeyChallenge { challenge, options }))
}

/// Check an assertion against the stored passkey it names, locked so its
/// counter moves once, and record the use. Returns the passkey's user and
/// name, with `tx` still open.
async fn verify(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    wa: &Webauthn,
    origin: &UiOrigin,
    auth: DiscoverableAuthentication,
    credential: &PublicKeyCredential,
) -> Result<(Uuid, String), ApiError> {
    let (handle, cred_id) = wa
        .identify_discoverable_authentication(credential)
        .map_err(|_| refused())?;
    let stored = passkeys::lock_by_credential(tx, cred_id)
        .await?
        .filter(|p| p.user_id == handle && p.rp_id == origin.rp_id)
        .ok_or_else(refused)?;
    let mut passkey: Passkey = serde_json::from_value(stored.passkey).map_err(internal)?;
    let result = wa
        .finish_discoverable_authentication_v2(credential, auth, &passkey)
        .map_err(|e| {
            tracing::info!(error = %e, passkey = %stored.id, "passkey assertion refused");
            refused()
        })?;
    if !result.user_verified() {
        return Err(refused());
    }
    let updated = match passkey.update_credential(&result) {
        Some(true) => Some(serde_json::to_value(&passkey).map_err(internal)?),
        _ => None,
    };
    passkeys::used(tx, stored.id, updated).await?;
    if !sessions::enabled(tx, stored.user_id).await? {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "user disabled"));
    }
    Ok((stored.user_id, stored.name))
}

async fn user_name(state: &AppState, user: Uuid) -> Result<String, ApiError> {
    Ok(anastro_db::orgs::find_user(db(state)?, &user.to_string())
        .await?
        .map(|(_, name)| name)
        .unwrap_or_default())
}

/// Finish signing in with a passkey: the response sets the session cookie.
#[utoipa::path(
    post,
    path = "/v1/auth/passkeys/sign-ins/complete",
    tag = "auth",
    operation_id = "finish_passkey_sign_in",
    extensions(("x-roles" = json!(["public"]))),
    request_body = UsePasskey,
    responses(
        (status = 200, body = SignedIn),
        (status = 401, description = "The passkey didn't sign you in", body = Problem),
        (status = 404, description = "No such challenge", body = Problem),
    )
)]
async fn finish_passkey_sign_in(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    Json(req): Json<UsePasskey>,
) -> Result<Response, ApiError> {
    let browser = browser_name(req.name.as_deref())?;
    let (origin, wa) = webauthn(&state, &headers, &principal)?;
    let db = db(&state)?;
    let challenge = passkeys::take_challenge(db, req.challenge, Ceremony::SignIn)
        .await?
        .filter(|c| c.rp_id == origin.rp_id)
        .ok_or_else(expired)?;
    let auth: DiscoverableAuthentication =
        serde_json::from_value(challenge.state).map_err(internal)?;
    let credential: PublicKeyCredential =
        serde_json::from_value(req.credential).map_err(bad("credential"))?;
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let (user, passkey) = verify(&mut tx, &wa, &origin, auth, &credential).await?;
    let session = sessions::create(
        &mut tx,
        user,
        &browser,
        &format!("passkey:{passkey}"),
        AuthMethod::Passkey,
        state.auth.lifetimes,
    )
    .await?;
    tx.commit().await?;
    drop(conn);
    leave_session(&state, &principal).await?;
    let name = user_name(&state, user).await?;
    Ok((
        [(
            header::SET_COOKIE,
            session_cookie(&headers, &session.token, session.expires_at),
        )],
        Json(SignedIn { user, name }),
    )
        .into_response())
}

/// Start re-authenticating this web session with one of your passkeys, for
/// sensitive actions (§18.2).
#[utoipa::path(
    post,
    path = "/v1/auth/passkeys/reauths",
    tag = "auth",
    operation_id = "start_passkey_reauth",
    extensions(("x-roles" = json!(["authenticated"]))),
    responses(
        (status = 200, body = PasskeyChallenge),
        (status = 400, description = "Not a web session", body = Problem),
        (status = 404, description = "No passkeys at this hostname", body = Problem),
    )
)]
async fn start_passkey_reauth(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(source): Extension<FlowSource>,
    headers: HeaderMap,
) -> Result<Json<PasskeyChallenge>, ApiError> {
    let (id, _) = user(&principal)?;
    let session = principal.web_session().ok_or_else(|| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "only a web session re-authenticates: a device proves itself on every request",
        )
    })?;
    let (origin, wa) = webauthn(&state, &headers, &principal)?;
    let db = db(&state)?;
    let mine: Vec<Passkey> = passkeys::list(db, id, Some(&origin.rp_id))
        .await?
        .into_iter()
        .filter_map(|p| serde_json::from_value(p.passkey).ok())
        .collect();
    if mine.is_empty() {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "you have no passkey at this hostname",
        ));
    }
    let (rcr, auth) = wa
        .start_discoverable_authentication()
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, format!("passkeys: {e}")))?;
    let mut options = serde_json::to_value(&rcr).map_err(internal)?;
    if let Some(o) = options.as_object_mut() {
        o.remove("mediation");
    }
    // Offer only your own passkeys; the answer is checked against them anyway.
    options["publicKey"]["allowCredentials"] = mine
        .iter()
        .map(|p| {
            json!({
                "type": "public-key",
                "id": data_encoding::BASE64URL_NOPAD.encode(p.cred_id()),
            })
        })
        .collect();
    let challenge = passkeys::put_challenge(
        db,
        Ceremony::Reauth,
        Some(id),
        Some(session),
        &origin.rp_id,
        serde_json::to_value(&auth).map_err(internal)?,
        source.0,
    )
    .await?
    .ok_or_else(too_many)?;
    Ok(Json(PasskeyChallenge { challenge, options }))
}

/// Finish re-authenticating: sensitive actions are open to this session for
/// `[auth] step_up`.
#[utoipa::path(
    post,
    path = "/v1/auth/passkeys/reauths/complete",
    tag = "auth",
    operation_id = "finish_passkey_reauth",
    extensions(("x-roles" = json!(["authenticated"]))),
    request_body = UsePasskey,
    responses(
        (status = 200, body = SignedIn),
        (status = 401, description = "Not one of your passkeys, or it didn't verify", body = Problem),
        (status = 404, description = "No such challenge", body = Problem),
    )
)]
async fn finish_passkey_reauth(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    Json(req): Json<UsePasskey>,
) -> Result<Json<SignedIn>, ApiError> {
    let (id, name) = user(&principal)?;
    let session = principal.web_session();
    let (origin, wa) = webauthn(&state, &headers, &principal)?;
    let db = db(&state)?;
    let challenge = passkeys::take_challenge(db, req.challenge, Ceremony::Reauth)
        .await?
        .filter(|c| {
            c.user_id == Some(id)
                && c.session_id.is_some()
                && c.session_id == session
                && c.rp_id == origin.rp_id
        })
        .ok_or_else(expired)?;
    let auth: DiscoverableAuthentication =
        serde_json::from_value(challenge.state).map_err(internal)?;
    let credential: PublicKeyCredential =
        serde_json::from_value(req.credential).map_err(bad("credential"))?;
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let (user, _) = verify(&mut tx, &wa, &origin, auth, &credential).await?;
    if user != id {
        return Err(refused());
    }
    let session = session.ok_or_else(expired)?;
    if !sessions::reauthenticate(&mut tx, id, session, AuthMethod::Passkey).await? {
        return Err(expired());
    }
    tx.commit().await?;
    Ok(Json(SignedIn {
        user: id,
        name: name.to_owned(),
    }))
}
