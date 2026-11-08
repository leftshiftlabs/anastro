//! Terminals (§15.3): a WebSocket on `apid`, bridged to the host agent's
//! terminal on `anastro/host/1`, so it reaches the machine by its ID wherever
//! it runs.
//!
//! Binary (or text) messages from the client are keystrokes; a text message
//! `{"type":"resize","rows":R,"cols":C}` resizes the PTY. Everything the
//! terminal prints comes back as binary messages.

use anastro_agent_proto::TERMINAL_UPGRADE;
use anastro_api_types::Problem;
use anastro_db::machines as db;
use anastro_iroh_transport::{Method, build, header, send_over, upgraded};
use axum::Extension;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use utoipa::IntoParams;
use utoipa::openapi::extensions::Extensions;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::db as database;
use super::machines::machine_for;
use crate::auth::Principal;
use crate::{ApiError, AppState};

const PATH: &str = "/v1/machines/{id}/terminal";

pub fn router() -> OpenApiRouter<AppState> {
    let mut router = OpenApiRouter::new().routes(routes!(terminal));
    // On the path, not the operation: one extension per map keeps the
    // generated document stable.
    if let Some(item) = router.get_openapi_mut().paths.paths.get_mut(PATH) {
        item.extensions = Some(Extensions::from_iter([(
            "x-websocket",
            serde_json::json!({
                "client": {
                    "binary": "keystrokes",
                    "text": { "type": "resize", "rows": "integer", "cols": "integer" },
                },
                "server": { "binary": "terminal output" },
            }),
        )]));
    }
    router
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct TerminalQuery {
    /// Default 24.
    rows: Option<u16>,
    /// Default 80.
    cols: Option<u16>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Control {
    Resize { rows: u16, cols: u16 },
}

/// A login shell in the machine, over a WebSocket. Counts as activity.
#[utoipa::path(
    get,
    path = "/v1/machines/{id}/terminal",
    tag = "machines",
    operation_id = "machine_terminal",
    extensions(
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "machine", "path": "id" })),
    ),
    params(("id" = Uuid, Path), TerminalQuery),
    responses(
        (status = 101, description = "Switching to the WebSocket"),
        (status = 404, body = Problem),
        (status = 409, description = "The machine isn't running", body = Problem),
        (status = 503, body = Problem),
    )
)]
async fn terminal(
    State(app): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Query(q): Query<TerminalQuery>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let db = database(&app)?;
    let m = machine_for(db, &principal, id).await?;
    let (Some(host), "running") = (m.host_id, m.state.as_str()) else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "the machine isn't running",
        ));
    };
    let host = db::get_host(db, host)
        .await?
        .ok_or_else(|| unavailable("the machine's host is gone"))?;
    let link = app
        .hosts
        .clone()
        .ok_or_else(|| unavailable("this apid can't reach host agents"))?;
    let addrs = host.inventory().map(|i| i.addrs).unwrap_or_default();
    let path = format!(
        "/v1/machines/{id}/terminal?rows={}&cols={}",
        q.rows.unwrap_or(24),
        q.cols.unwrap_or(80)
    );
    let remote = async {
        let io = link.open(&host.endpoint_id, &addrs).await?;
        let mut req = build(Method::GET, &path, None)?;
        req.headers_mut().insert(
            header::CONNECTION,
            header::HeaderValue::from_static("upgrade"),
        );
        req.headers_mut().insert(
            header::UPGRADE,
            header::HeaderValue::from_static(TERMINAL_UPGRADE),
        );
        upgraded(send_over(io, req).await?).await
    };
    let remote = remote
        .await
        .map_err(|e| unavailable(&format!("opening the terminal: {e:#}")))?;
    db::touch(db, id).await?;
    Ok(ws.on_upgrade(move |socket| bridge(socket, remote)))
}

fn unavailable(detail: &str) -> ApiError {
    ApiError::new(StatusCode::SERVICE_UNAVAILABLE, detail)
}

async fn bridge(mut socket: WebSocket, remote: anastro_iroh_transport::Upgraded) {
    let (mut from_host, mut to_host) = tokio::io::split(remote);
    let mut buf = vec![0u8; 16 << 10];
    loop {
        tokio::select! {
            msg = socket.recv() => {
                let bytes = match msg {
                    Some(Ok(Message::Binary(b))) => b.to_vec(),
                    Some(Ok(Message::Text(t))) => match serde_json::from_str::<Control>(&t) {
                        // The guest agent takes window sizes in its byte stream.
                        Ok(Control::Resize { rows, cols }) => format!("\x1b[8;{rows};{cols}t").into_bytes(),
                        Err(_) => t.as_bytes().to_vec(),
                    },
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                    Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                };
                if to_host.write_all(&bytes).await.is_err() {
                    break;
                }
            }
            n = from_host.read(&mut buf) => match n {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if socket.send(Message::Binary(buf[..n].to_vec().into())).await.is_err() {
                        break;
                    }
                }
            },
        }
    }
    to_host.shutdown().await.ok();
    socket.send(Message::Close(None)).await.ok();
}
