//! Identity endpoints: who am I, and devices: approving one by its key,
//! replacing, revoking (§18.3).

use anastro_api_types::{
    ClientNode, Device, DeviceInfo, EnrollDevice, EnrolledDevice, Problem, PushTestResult,
    PushToken, ReplaceDevice, SignedConfig, WhoAmI,
};
use anastro_db::auth::{self, Replace};
use anastro_iroh_transport::EndpointId;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::db;
use crate::auth::Principal;
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(whoami))
        .routes(routes!(list_devices, enroll_device))
        .routes(routes!(replace_device))
        .routes(routes!(update_device_info))
        .routes(routes!(set_push_token, clear_push_token))
        .routes(routes!(test_push))
        .routes(routes!(revoke_device))
        .routes(routes!(revoke_my_tokens))
}

#[utoipa::path(
    get,
    path = "/v1/auth/whoami",
    tag = "auth",
    operation_id = "whoami",
    extensions(("x-roles" = json!(["public"]))),
    responses((status = 200, body = WhoAmI))
)]
async fn whoami(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Json<WhoAmI> {
    Json(match principal {
        Principal::Anonymous => WhoAmI::Anonymous,
        Principal::User {
            id,
            name,
            cluster_role,
            device,
            ..
        } => WhoAmI::User {
            cluster_id: state.cluster_id,
            id,
            name,
            cluster_role,
            device,
            onepassword: state.integrations.as_ref().is_some_and(|i| i.onepassword()),
        },
        Principal::ServiceAccount {
            id,
            name,
            org,
            project,
            role,
            ..
        } => WhoAmI::ServiceAccount {
            id,
            name,
            org,
            project,
            role,
        },
        Principal::Node { name } => WhoAmI::Node { name },
        Principal::Thread {
            id,
            project,
            acting_as,
            ..
        } => WhoAmI::Thread {
            id,
            project,
            acting_as,
        },
        // Only the node API admits operator keys, only dwfs/1 runners and
        // only `anastro/agent/1` host agents; the agents socket isn't a
        // caller with an identity.
        Principal::Operator { .. }
        | Principal::Deploy { .. }
        | Principal::Plan { .. }
        | Principal::Runner { .. }
        | Principal::Host { .. }
        | Principal::Agents => WhoAmI::Anonymous,
        Principal::Enrollment { id } => match enrollment(&state, id).await {
            Some(e) => e,
            None => WhoAmI::Anonymous,
        },
    })
}

/// What an invite's or recovery link's key is for, while it's live.
async fn enrollment(state: &AppState, id: Uuid) -> Option<WhoAmI> {
    let e = anastro_db::enrollments::get(state.db.as_ref()?, id)
        .await
        .ok()
        .flatten()?;
    Some(WhoAmI::Enrollment {
        purpose: e.kind,
        user: e.user_id,
        user_name: e.user_name,
        email: e.email,
        org: e.org_name,
        role: e.org_role,
        project: e.project_name,
        project_role: e.project_role,
        expires_at: e.expires_at,
    })
}

/// Your devices, including revoked and expired ones.
#[utoipa::path(
    get,
    path = "/v1/auth/devices",
    tag = "auth",
    operation_id = "list_devices",
    extensions(("x-roles" = json!(["authenticated"]))),
    responses((status = 200, body = Vec<Device>))
)]
async fn list_devices(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<Vec<Device>>, ApiError> {
    let Principal::User { id, device, .. } = principal else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "only users have devices",
        ));
    };
    let devices = auth::list_devices(db(&state)?, id).await?;
    Ok(Json(
        devices
            .into_iter()
            .map(|d| Device {
                current: d.endpoint_id == device,
                endpoint_id: d.endpoint_id,
                name: d.name,
                approved_at: d.approved_at,
                expires_at: d.expires_at,
                revoked_at: d.revoked_at,
                info: from_json(d.info),
            })
            .collect(),
    ))
}

/// Enroll a key as one of your devices outright: the phone a signed-in
/// browser shows a QR code to, carrying a key the browser made for it. A
/// sensitive action, as approving a device login is (§18.2). The answer
/// names the nodes for the device's client file.
#[utoipa::path(
    post,
    path = "/v1/auth/devices",
    tag = "auth",
    operation_id = "enroll_device",
    extensions(("x-roles" = json!(["authenticated"]))),
    request_body = EnrollDevice,
    responses(
        (status = 201, body = EnrolledDevice),
        (status = 400, body = Problem),
        (status = 409, description = "The key is already enrolled", body = Problem),
    )
)]
async fn enroll_device(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(req): Json<EnrollDevice>,
) -> Result<(StatusCode, Json<EnrolledDevice>), ApiError> {
    let Principal::User { id: user, .. } = principal else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "only users enroll devices",
        ));
    };
    let endpoint_id: EndpointId = req.endpoint_id.parse().map_err(|_| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "endpoint_id is not an iroh endpoint ID",
        )
    })?;
    let endpoint_id = endpoint_id.to_string();
    let name = device_name(&req.name)?;
    let info = device_info(req.info)?;
    let now = time::OffsetDateTime::now_utc();
    let expires_at = if req.pairing {
        Some(now + PAIRING_LIFETIME)
    } else {
        req.expires_in_days
            .map(|d| now + time::Duration::days(d.into()))
    };
    let db = db(&state)?;
    if !auth::enroll_device(
        db,
        user,
        &endpoint_id,
        name,
        expires_at,
        req.pairing,
        &to_json(&info),
    )
    .await?
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "that key is already enrolled",
        ));
    }
    let nodes = client_nodes(&state).await?;
    Ok((
        StatusCode::CREATED,
        Json(EnrolledDevice {
            device: Device {
                endpoint_id,
                name: name.to_owned(),
                approved_at: time::OffsetDateTime::now_utc(),
                expires_at,
                revoked_at: None,
                current: false,
                info,
            },
            nodes,
        }),
    ))
}

/// How long a phone has to scan its QR code and swap in its own key.
const PAIRING_LIFETIME: time::Duration = time::Duration::minutes(10);

/// Put a new key in place of the device key calling, by the same name: the
/// key a phone makes and keeps, for the pairing key its QR code carried
/// (§15.7), or a rotated one. The calling key stops working at once.
#[utoipa::path(
    post,
    path = "/v1/auth/devices/replace",
    tag = "auth",
    operation_id = "replace_device",
    extensions(("x-roles" = json!(["authenticated"]))),
    request_body = ReplaceDevice,
    responses(
        (status = 200, body = Device),
        (status = 400, body = Problem),
        (status = 404, description = "The calling key isn't an active device", body = Problem),
        (status = 409, description = "The new key is already enrolled", body = Problem),
    )
)]
async fn replace_device(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(req): Json<ReplaceDevice>,
) -> Result<Json<Device>, ApiError> {
    let Principal::User {
        id: user,
        device,
        key: None,
        ..
    } = principal
    else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "only a user's device key replaces itself",
        ));
    };
    let old = device.strip_prefix(auth::PAIRING).unwrap_or(&device);
    if old.parse::<EndpointId>().is_err() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "only a device key replaces itself, not an API key",
        ));
    }
    let new: EndpointId = req.endpoint_id.parse().map_err(|_| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "endpoint_id is not an iroh endpoint ID",
        )
    })?;
    let new = new.to_string();
    let info = req.info.map(device_info).transpose()?.map(|i| to_json(&i));
    match auth::replace_device(db(&state)?, user, old, &new, info.as_ref()).await? {
        Replace::Replaced {
            name,
            expires_at,
            info,
        } => Ok(Json(Device {
            endpoint_id: new,
            name,
            approved_at: time::OffsetDateTime::now_utc(),
            expires_at,
            revoked_at: None,
            current: false,
            info: from_json(info),
        })),
        Replace::NotFound => Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "the calling key isn't an active device",
        )),
        Replace::Taken => Err(ApiError::new(
            StatusCode::CONFLICT,
            "that key is already enrolled",
        )),
    }
}

/// Record what the device key calling says about itself now: its OS
/// version after an update, say. The apps send it each time they connect.
#[utoipa::path(
    put,
    path = "/v1/auth/devices/info",
    tag = "auth",
    operation_id = "update_device_info",
    extensions(("x-roles" = json!(["authenticated"]))),
    request_body = DeviceInfo,
    responses(
        (status = 204, description = "Recorded"),
        (status = 400, body = Problem),
        (status = 404, description = "The caller isn't an active device key", body = Problem),
    )
)]
async fn update_device_info(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(info): Json<DeviceInfo>,
) -> Result<StatusCode, ApiError> {
    let Principal::User {
        id: user,
        device,
        key: None,
        ..
    } = principal
    else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "only a device key describes itself",
        ));
    };
    let info = device_info(info)?;
    if auth::update_device_info(db(&state)?, user, &device, &to_json(&info)).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "the caller isn't an active device key",
        ))
    }
}

/// The calling device key, which only a device key is (not an API key).
fn calling_device(principal: Principal, what: &str) -> Result<(Uuid, String), ApiError> {
    match principal {
        Principal::User {
            id,
            device,
            key: None,
            ..
        } if !device.contains(':') => Ok((id, device)),
        _ => Err(ApiError::new(StatusCode::FORBIDDEN, what)),
    }
}

/// Push this phone's notifications to its APNs device token (§15.7). The
/// app sends it each time it connects; revoking the device drops it.
#[utoipa::path(
    put,
    path = "/v1/auth/devices/push",
    tag = "auth",
    operation_id = "set_push_token",
    extensions(("x-roles" = json!(["authenticated"]))),
    request_body = PushToken,
    responses(
        (status = 204, description = "Kept"),
        (status = 400, body = Problem),
        (status = 404, description = "The caller isn't an active device key", body = Problem),
    )
)]
async fn set_push_token(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(body): Json<PushToken>,
) -> Result<StatusCode, ApiError> {
    let (user, device) = calling_device(principal, "only a device key takes notifications")?;
    let token = body.token.trim().to_ascii_lowercase();
    if !(16..=200).contains(&token.len()) || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "an APNs device token is hex",
        ));
    }
    if anastro_db::push::set_token(db(&state)?, user, &device, &token, body.sandbox).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "the caller isn't an active device key",
        ))
    }
}

/// Stop pushing this phone's notifications.
#[utoipa::path(
    delete,
    path = "/v1/auth/devices/push",
    tag = "auth",
    operation_id = "clear_push_token",
    extensions(("x-roles" = json!(["authenticated"]))),
    responses(
        (status = 204, description = "No longer pushed, if it was"),
    )
)]
async fn clear_push_token(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<StatusCode, ApiError> {
    let (user, device) = calling_device(principal, "only a device key takes notifications")?;
    anastro_db::push::clear_token(db(&state)?, user, &device).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Send a test notification to each of your phones, to check the cluster's
/// APNs key (`[push.apns]`) and the phones' tokens.
#[utoipa::path(
    post,
    path = "/v1/auth/devices/push/test",
    tag = "auth",
    operation_id = "test_push",
    extensions(("x-roles" = json!(["authenticated"]))),
    responses(
        (status = 200, description = "What each phone's notification did; none without a phone", body = Vec<PushTestResult>),
        (status = 503, description = "The cluster has no APNs key", body = Problem),
    )
)]
async fn test_push(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<Vec<PushTestResult>>, ApiError> {
    let Principal::User { id: user, .. } = principal else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "only a person has phones",
        ));
    };
    let Some(apns) = state.push.clone() else {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "the cluster has no APNs key: set [push.apns] in its config",
        ));
    };
    let db = db(&state)?;
    let badge = anastro_db::push::waiting(db, user).await?;
    let note = crate::push::Notification {
        alert: Some(crate::push::Alert {
            title: "Test notification".into(),
            body: "Anastro can reach this phone.".into(),
            thread: None,
            link: None,
        }),
        badge,
    };
    let mut out = Vec::new();
    for r in anastro_db::push::devices(db, user).await? {
        let sent = apns.send_to(db, &r, &note).await;
        let error = match sent {
            crate::push::Sent::Delivered => None,
            crate::push::Sent::BadToken(why) | crate::push::Sent::Failed(why) => Some(why),
        };
        out.push(PushTestResult {
            endpoint_id: r.endpoint_id,
            name: r.name,
            delivered: error.is_none(),
            error,
        });
    }
    Ok(Json(out))
}

/// The control-plane nodes a new device reaches, by their relays, for its
/// client file or a link (§5.5).
pub(crate) async fn client_nodes(state: &AppState) -> Result<Vec<ClientNode>, ApiError> {
    let relays = control_plane_relays(state);
    Ok(auth::list_nodes(db(state)?)
        .await?
        .into_iter()
        .map(|n| ClientNode {
            relay: relays.get(&n.name).cloned(),
            name: n.name,
            node_id: n.endpoint_id,
        })
        .collect())
}

/// The control-plane nodes' relays, from this node's signed config
/// (`iroh.control_plane_relays`); none when `apid` wasn't told where it is.
fn control_plane_relays(state: &AppState) -> std::collections::BTreeMap<String, String> {
    let read = || -> Option<_> {
        let text = std::fs::read_to_string(state.node_config.as_ref()?).ok()?;
        let signed: SignedConfig = serde_json::from_str(&text).ok()?;
        let config: toml::Table = toml::from_str(&signed.config).ok()?;
        let relays = config
            .get("iroh")?
            .get("control_plane_relays")?
            .as_table()?;
        Some(
            relays
                .iter()
                .filter_map(|(name, url)| Some((name.clone(), url.as_str()?.to_owned())))
                .collect(),
        )
    };
    read().unwrap_or_default()
}

/// Revoke one of your devices. It is disconnected from every node within seconds.
#[utoipa::path(
    delete,
    path = "/v1/auth/devices/{endpoint_id}",
    tag = "auth",
    operation_id = "revoke_device",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("endpoint_id" = String, Path)),
    responses(
        (status = 204, description = "Revoked"),
        (status = 404, description = "Not one of your active devices", body = Problem),
    )
)]
async fn revoke_device(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(endpoint_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let Principal::User { id, .. } = principal else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "only users have devices",
        ));
    };
    if auth::revoke_device(db(&state)?, id, &endpoint_id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "not one of your active devices",
        ))
    }
}

/// Make every API key and token of yours issued so far stop working: your
/// keys, personal inference tokens, and thread and machine tokens acting as
/// you (running ones get new ones). Your devices stay signed in.
#[utoipa::path(
    post,
    path = "/v1/auth/revoke-tokens",
    tag = "auth",
    operation_id = "revoke_my_tokens",
    extensions(("x-roles" = json!(["authenticated"]))),
    responses((status = 204, description = "Revoked"))
)]
async fn revoke_my_tokens(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<StatusCode, ApiError> {
    let Principal::User { id, .. } = principal else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "only users have tokens of their own",
        ));
    };
    auth::revoke_user_tokens(db(&state)?, id, &principal.subject()).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// A device's own description, trimmed: each field at most 128 printable
/// characters, and empty ones dropped.
pub(crate) fn device_info(info: DeviceInfo) -> Result<DeviceInfo, ApiError> {
    let field = |value: Option<String>, what: &str| -> Result<Option<String>, ApiError> {
        let Some(value) = value else { return Ok(None) };
        let value = value.trim();
        if value.chars().count() > 128 || value.chars().any(char::is_control) {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                format!("info.{what} must be at most 128 printable characters"),
            ));
        }
        Ok((!value.is_empty()).then(|| value.to_owned()))
    };
    Ok(DeviceInfo {
        kind: info.kind,
        hostname: field(info.hostname, "hostname")?,
        os: field(info.os, "os")?,
        os_version: field(info.os_version, "os_version")?,
        model: field(info.model, "model")?,
        arch: field(info.arch, "arch")?,
        client: field(info.client, "client")?,
    })
}

pub(crate) fn to_json(info: &DeviceInfo) -> serde_json::Value {
    serde_json::to_value(info).unwrap_or_else(|_| serde_json::json!({}))
}

/// Stored info; none, if this build can't read it.
pub(crate) fn from_json(value: serde_json::Value) -> DeviceInfo {
    serde_json::from_value(value).unwrap_or_default()
}

pub(crate) fn device_name(name: &str) -> Result<&str, ApiError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "name must be 1-64 printable characters",
        ));
    }
    Ok(name)
}
