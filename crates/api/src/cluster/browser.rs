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
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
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
use crate::{ApiError, AppState};

const PATH: &str = "/v1/machines/{id}/browser";

/// Screenshots and screencast frames are a few MiB at most; a page's DOM
/// or a big evaluation's result can be more.
const MAX_MESSAGE: usize = 64 << 20;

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
    Ok(ws
        .max_message_size(MAX_MESSAGE)
        .max_frame_size(MAX_MESSAGE)
        .on_upgrade(move |socket| relay(socket, devtools)))
}

/// Both ways, as they are, until either side closes.
async fn relay<S>(socket: WebSocket, devtools: tokio_tungstenite::WebSocketStream<S>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let (mut to_client, mut from_client) = socket.split();
    let (mut to_browser, mut from_browser) = devtools.split();
    loop {
        tokio::select! {
            msg = from_client.next() => {
                let up = match msg {
                    Some(Ok(Message::Text(t))) => Upstream::text(t.as_str()),
                    Some(Ok(Message::Binary(b))) => Upstream::binary(b),
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                    Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                };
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
    let _ = to_client.send(Message::Close(None)).await;
    let _ = to_browser.close().await;
}
