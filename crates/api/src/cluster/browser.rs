//! A machine's browser (§15.3): a WebSocket on `apid` that is the browser's
//! own DevTools WebSocket, bridged through the host agent to the headless
//! Chromium in the machine, so it reaches the machine by its ID wherever it
//! runs. Messages are the Chrome DevTools Protocol's, passed on as they are
//! both ways: the agent's browser tools and the web UI's view of the browser
//! are clients of the same browser.
//!
//! The browser is started by the first connection and runs while the machine
//! does. A live move ends the socket (the machine's browser goes on, on its
//! new host); clients connect again.

use anastro_api_types::Problem;
use axum::Extension;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade, close_code};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use futures::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message as Upstream;
use utoipa::openapi::extensions::Extensions;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::db as database;
use super::exec::Host;
use super::machines::machine_for;
use crate::auth::Principal;
use crate::auth::resource::{self, Kind};
use crate::{ApiError, AppState};

const PATH: &str = "/v1/machines/{id}/browser";

/// Screenshots and screencast frames are a few MiB at most; a page's DOM
/// or a big evaluation's result can be more.
const MAX_MESSAGE: usize = 64 << 20;

/// Close an idle socket soon after its authorization changes. Commands are
/// checked synchronously as well, so no CDP operation crosses a stale socket.
const AUTHORIZATION_RECHECK: std::time::Duration = std::time::Duration::from_millis(250);

/// The machine identity and placement this socket was authorized for. Any
/// change makes the capability stale, including a live move's generation
/// change. A reconnect binds to the replacement generation.
#[derive(Clone, Copy)]
struct Binding {
    machine: Uuid,
    project: Uuid,
    owner: Uuid,
    thread: Option<Uuid>,
    generation: i64,
}

pub fn router() -> OpenApiRouter<AppState> {
    let mut router = OpenApiRouter::new().routes(routes!(browser));
    if let Some(item) = router.get_openapi_mut().paths.paths.get_mut(PATH) {
        item.extensions = Some(Extensions::from_iter([(
            "x-websocket",
            serde_json::json!({
                "client": { "text": "a Chrome DevTools Protocol command" },
                "server": { "text": "a Chrome DevTools Protocol response or event" },
            }),
        )]));
    }
    router
}

/// The machine's browser's DevTools WebSocket. Starts the browser if it
/// isn't running. Counts as activity.
#[utoipa::path(
    get,
    path = "/v1/machines/{id}/browser",
    tag = "machines",
    operation_id = "machine_browser",
    extensions(
        ("x-roles" = json!(["project:editor", "thread"])),
        ("x-resource" = json!({ "kind": "machine", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    responses(
        (status = 101, description = "Switching to the WebSocket"),
        (status = 404, body = Problem),
        (status = 409, description = "The machine isn't running, or has no browser", body = Problem),
        (status = 503, body = Problem),
    )
)]
async fn browser(
    State(app): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let db = database(&app)?;
    let m = machine_for(db, &principal, id).await?;
    if m.host_id.is_none() || m.state != "running" {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "the machine isn't running",
        ));
    }
    let host = Host::of(&app, &m).await?;
    let (stream, path) = host.browser(id).await?;
    // Chromium checks the Host header of a DevTools connection: it must be
    // an IP address or localhost.
    let (devtools, _) = tokio_tungstenite::client_async(format!("ws://127.0.0.1{path}"), stream)
        .await
        .map_err(|e| {
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                format!("opening the browser's DevTools socket: {e}"),
            )
        })?;
    anastro_db::machines::touch(db, id).await?;
    let binding = Binding {
        machine: id,
        project: m.project_id,
        owner: m.owner_id,
        thread: m.thread_id,
        generation: m.generation,
    };
    Ok(ws
        .max_message_size(MAX_MESSAGE)
        .max_frame_size(MAX_MESSAGE)
        .on_upgrade(move |socket| relay(socket, devtools, app, principal, binding)))
}

/// Both ways, as they are, until either side closes.
async fn relay<S>(
    socket: WebSocket,
    devtools: tokio_tungstenite::WebSocketStream<S>,
    app: AppState,
    principal: Principal,
    binding: Binding,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let (mut to_client, mut from_client) = socket.split();
    let (mut to_browser, mut from_browser) = devtools.split();
    let mut authorization = tokio::time::interval(AUTHORIZATION_RECHECK);
    authorization.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut revoked = false;
    loop {
        tokio::select! {
            _ = authorization.tick() => {
                if !authorized(&app, &principal, binding).await {
                    revoked = true;
                    break;
                }
            }
            msg = from_client.next() => {
                let up = match msg {
                    Some(Ok(Message::Text(t))) => Upstream::text(t.as_str()),
                    Some(Ok(Message::Binary(b))) => Upstream::binary(b),
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                    Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                };
                // This is the security boundary. Do not forward a command
                // until current database state authorizes this exact binding.
                if !authorized(&app, &principal, binding).await {
                    revoked = true;
                    break;
                }
                if to_browser.send(up).await.is_err() {
                    break;
                }
            }
            msg = from_browser.next() => {
                let down = match msg {
                    Some(Ok(Upstream::Text(t))) => Message::Text(t.as_str().into()),
                    Some(Ok(Upstream::Binary(b))) => Message::Binary(b),
                    Some(Ok(Upstream::Ping(_) | Upstream::Pong(_) | Upstream::Frame(_))) => continue,
                    Some(Ok(Upstream::Close(_)) | Err(_)) | None => break,
                };
                if to_client.send(down).await.is_err() {
                    break;
                }
            }
        }
    }
    let close = revoked.then(|| CloseFrame {
        code: close_code::POLICY,
        reason: "browser authorization changed".into(),
    });
    let _ = to_client.send(Message::Close(close)).await;
    let _ = to_browser.close().await;
}

/// Rebuild the authorization decision from current database state. Any
/// lookup error denies access, so a database outage cannot leave a cached
/// browser capability usable.
async fn authorized(app: &AppState, principal: &Principal, binding: Binding) -> bool {
    let Some(db) = app.db.as_ref() else {
        return false;
    };
    let Ok(Some(machine)) = anastro_db::machines::get(db, binding.machine).await else {
        return false;
    };
    if machine.project_id != binding.project
        || machine.owner_id != binding.owner
        || machine.thread_id != binding.thread
        || machine.generation != binding.generation
        || machine.state != "running"
        || machine.desired_state != "running"
    {
        return false;
    }
    let Ok(current) = principal_is_current(app, principal).await else {
        return false;
    };
    if !current {
        return false;
    }
    if resource::require(
        db,
        principal,
        Kind::Machine,
        &binding.machine.to_string(),
        "project:editor",
    )
    .await
    .is_err()
    {
        return false;
    }
    machine_for(db, principal, binding.machine).await.is_ok()
}

/// Check that the credential represented by `principal` has not been
/// revoked, reassigned, disabled or deleted since the WebSocket handshake.
async fn principal_is_current(app: &AppState, principal: &Principal) -> Result<bool, sqlx::Error> {
    use anastro_db::api_tokens::Owner;
    use anastro_db::auth::Identity;

    let db = app.db.as_ref().expect("checked by authorized");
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
