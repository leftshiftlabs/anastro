//! Project notes, edited live (§15.3): a Yjs document per project, synced
//! over a WebSocket with the y-websocket protocol (sync step 1 and 2,
//! updates, awareness), as TipTap's collaboration extension speaks it.
//!
//! Each apid keeps a room per project its editors have open: the document
//! (with `yrs`), who's there and their cursors (awareness), and the sockets.
//! An edit applies to the room and goes to its other sockets at once, and
//! is kept in Postgres (`notes::append`), which announces it; every other
//! apid with the room open takes it from there, so editors on different
//! control-plane nodes see each other. Awareness goes the same way, in the
//! announcement itself. When a room's last editor leaves, the edits are
//! compacted into the stored state. Viewers see the edits but make none.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anastro_api_types::Problem;
use anastro_db::notes::{self, Stored};
use axum::Extension;
use axum::extract::State;
use axum::extract::ws::{CloseFrame, Message as Ws, WebSocket, WebSocketUpgrade, close_code};
use axum::response::Response;
use data_encoding::BASE64;
use tokio::sync::broadcast;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;
use yrs::sync::{Awareness, AwarenessUpdate, Message, MessageReader, SyncMessage};
use yrs::updates::decoder::{Decode, DecoderV1};
use yrs::updates::encoder::Encode;
use yrs::{Doc, ReadTxn, StateVector, Transact, Update};

use super::notes_doc;
use crate::auth::live::LiveAuthorization;
use crate::auth::{Access, Principal, Resource};
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(live_notes))
}

/// The project's notes as a document: the stored state (or the notes saved
/// whole before), with the edits since.
pub fn document(stored: &Stored) -> Doc {
    let doc = match (&stored.state, &stored.legacy) {
        (None, Some(legacy)) => notes_doc::from_prosemirror(legacy),
        _ => Doc::new(),
    };
    {
        let mut txn = doc.transact_mut();
        for u in stored
            .state
            .iter()
            .chain(stored.updates.iter().map(|(_, u)| u))
        {
            if let Ok(u) = Update::decode_v1(u) {
                let _ = txn.apply_update(u);
            }
        }
    }
    doc
}

fn state_of(doc: &Doc) -> Vec<u8> {
    doc.transact()
        .encode_state_as_update_v1(&StateVector::default())
}

/// This apid's rooms, and its name in the announcements.
pub struct NotesHub {
    rooms: tokio::sync::Mutex<HashMap<Uuid, Arc<Room>>>,
    origin: String,
    listening: AtomicBool,
    conns: AtomicU64,
}

impl Default for NotesHub {
    fn default() -> Self {
        Self {
            rooms: Default::default(),
            origin: Uuid::new_v4().to_string(),
            listening: AtomicBool::new(false),
            conns: AtomicU64::new(1),
        }
    }
}

struct Room {
    project: Uuid,
    awareness: Mutex<Awareness>,
    /// What goes to every socket but the one it came from (0: from elsewhere).
    tx: broadcast::Sender<(u64, Arc<Vec<u8>>)>,
    /// The newest stored edit the document has.
    seen: AtomicI64,
    /// The stored edits that came from this apid's sockets: already sent.
    mine: Mutex<HashSet<i64>>,
    sockets: AtomicU64,
}

impl Room {
    fn send(&self, from: u64, msg: &Message) {
        let _ = self.tx.send((from, Arc::new(msg.encode_v1())));
    }

    /// Apply stored edits (and the stored state, when it holds some this
    /// room missed), sending its sockets what they didn't make.
    fn take(&self, state: Option<Vec<u8>>, updates: Vec<(i64, Vec<u8>)>) {
        let aw = self.awareness.lock().expect("awareness");
        let doc = aw.doc();
        if let Some(state) = state
            && let Ok(u) = Update::decode_v1(&state)
        {
            let before = doc.transact().state_vector();
            let _ = doc.transact_mut().apply_update(u);
            let diff = doc.transact().encode_state_as_update_v1(&before);
            self.send(0, &Message::Sync(SyncMessage::Update(diff)));
        }
        let mut mine = self.mine.lock().expect("mine");
        for (id, bytes) in updates {
            if let Ok(u) = Update::decode_v1(&bytes) {
                let _ = doc.transact_mut().apply_update(u);
            }
            if !mine.remove(&id) {
                self.send(0, &Message::Sync(SyncMessage::Update(bytes)));
            }
            self.seen.fetch_max(id, Ordering::SeqCst);
        }
    }
}

impl NotesHub {
    /// The project's room, loaded if this apid hasn't it open.
    async fn join(self: &Arc<Self>, app: &AppState, project: Uuid) -> Result<Arc<Room>, ApiError> {
        let db = super::db(app)?;
        self.listen(app);
        let mut rooms = self.rooms.lock().await;
        if let Some(room) = rooms.get(&project) {
            room.sockets.fetch_add(1, Ordering::SeqCst);
            return Ok(room.clone());
        }
        notes::convert_legacy(db, project, |legacy| {
            state_of(&notes_doc::from_prosemirror(legacy))
        })
        .await?;
        let stored = notes::load(db, project).await?;
        let seen = stored
            .updates
            .last()
            .map_or(stored.compacted_through, |u| u.0);
        let awareness = Awareness::new(document(&stored));
        let (tx, _) = broadcast::channel(256);
        let room = Arc::new(Room {
            project,
            awareness: Mutex::new(awareness),
            tx,
            seen: AtomicI64::new(seen),
            mine: Mutex::default(),
            sockets: AtomicU64::new(1),
        });
        rooms.insert(project, room.clone());
        Ok(room)
    }

    /// A socket left: when it was the room's last, its edits are compacted
    /// and the room closes.
    async fn leave(self: &Arc<Self>, app: &AppState, room: &Arc<Room>) {
        let mut rooms = self.rooms.lock().await;
        if room.sockets.fetch_sub(1, Ordering::SeqCst) > 1 {
            return;
        }
        rooms.remove(&room.project);
        drop(rooms);
        if let Some(db) = app.db.as_ref() {
            let merged =
                notes::compact(db, room.project, |stored| Some(state_of(&document(stored)))).await;
            if let Err(e) = merged {
                tracing::warn!(project = %room.project, error = %e, "compacting a project's notes");
            }
        }
    }

    /// Hear other apids' edits and awareness, once per apid.
    fn listen(self: &Arc<Self>, app: &AppState) {
        if self.listening.swap(true, Ordering::SeqCst) {
            return;
        }
        let (hub, app) = (self.clone(), app.clone());
        tokio::spawn(async move {
            loop {
                if let Err(e) = hub.relay(&app).await {
                    tracing::warn!(error = %e, "listening for notes edits; again in a second");
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        });
    }

    async fn relay(self: &Arc<Self>, app: &AppState) -> Result<(), sqlx::Error> {
        let Some(db) = app.db.as_ref() else {
            return Ok(());
        };
        let mut listener = sqlx::postgres::PgListener::connect_with(db.pool()).await?;
        listener
            .listen_all([notes::CHANNEL, notes::AWARENESS_CHANNEL])
            .await?;
        // What was announced while nobody listened.
        let open: Vec<Arc<Room>> = self.rooms.lock().await.values().cloned().collect();
        for room in open {
            let (state, updates) =
                notes::catch_up(db, room.project, room.seen.load(Ordering::SeqCst)).await?;
            room.take(state, updates);
        }
        loop {
            let n = listener.recv().await?;
            let Ok(v) = serde_json::from_str::<serde_json::Value>(n.payload()) else {
                continue;
            };
            if v["origin"] == self.origin.as_str() {
                continue;
            }
            let Some(project) = v["project"].as_str().and_then(|p| p.parse::<Uuid>().ok()) else {
                continue;
            };
            let Some(room) = self.rooms.lock().await.get(&project).cloned() else {
                continue;
            };
            if n.channel() == notes::CHANNEL {
                let (state, updates) =
                    notes::catch_up(db, project, room.seen.load(Ordering::SeqCst)).await?;
                room.take(state, updates);
            } else if let Some(update) = v["update"]
                .as_str()
                .and_then(|u| BASE64.decode(u.as_bytes()).ok())
                && let Ok(update) = AwarenessUpdate::decode_v1(&update)
            {
                let _ = room
                    .awareness
                    .lock()
                    .expect("awareness")
                    .apply_update(update.clone());
                room.send(0, &Message::Awareness(update));
            }
        }
    }
}

/// The project's notes, live: a WebSocket speaking the y-websocket protocol
/// (binary frames). Editors' edits are kept and shared; a viewer's are
/// dropped.
#[utoipa::path(
    get,
    path = "/v1/projects/{project}/notes/live",
    tag = "projects",
    operation_id = "live_project_notes",
    extensions(
        ("x-roles" = json!(["project:viewer"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = uuid::Uuid, Path)),
    responses((status = 101, description = "Switching to the WebSocket"), (status = 404, body = Problem))
)]
async fn live_notes(
    State(app): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(access): Extension<Access>,
    Extension(resource): Extension<Resource>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let hub = app.notes.clone();
    let room = hub.join(&app, resource.id).await?;
    let authorization = SessionAuthorization {
        editor: access.has("project:editor"),
        by: principal.user(),
        live: LiveAuthorization::new(&app, &principal, resource),
    };
    Ok(ws.on_upgrade(move |socket| async move {
        let id = hub.conns.fetch_add(1, Ordering::SeqCst);
        if let Err(e) = session(&app, &hub, &room, socket, id, authorization).await {
            tracing::debug!(project = %room.project, error = %e, "a notes socket ended");
        }
        hub.leave(&app, &room).await;
    }))
}

struct SessionAuthorization {
    /// Authority at upgrade time is an upper bound. A viewer does not gain
    /// mutation rights by keeping its old socket open until a later promotion.
    editor: bool,
    by: Option<Uuid>,
    live: LiveAuthorization,
}

async fn session(
    app: &AppState,
    hub: &Arc<NotesHub>,
    room: &Arc<Room>,
    mut socket: WebSocket,
    id: u64,
    authorization: SessionAuthorization,
) -> anyhow::Result<()> {
    let db = app
        .db
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("no database"))?;
    let mut rx = room.tx.subscribe();
    // What it lacks of the document, and who's here.
    let hello = {
        let aw = room.awareness.lock().expect("awareness");
        let sv = aw.doc().transact().state_vector();
        let mut out = vec![Message::Sync(SyncMessage::SyncStep1(sv)).encode_v1()];
        if let Ok(update) = aw.update()
            && !update.clients.is_empty()
        {
            out.push(Message::Awareness(update).encode_v1());
        }
        out
    };
    for m in hello {
        socket.send(Ws::Binary(m.into())).await?;
    }
    let mut clients: HashSet<yrs::block::ClientID> = HashSet::new();
    let mut recheck = authorization.live.interval();
    let mut revoked = false;
    let result = 'session: loop {
        tokio::select! {
            _ = recheck.tick() => {
                if !authorization.live.authorized("project:viewer").await {
                    revoked = true;
                    break Ok(());
                }
            }
            msg = socket.recv() => {
                let bytes = match msg {
                    Some(Ok(Ws::Binary(b))) => b,
                    Some(Ok(Ws::Close(_))) | None => break Ok(()),
                    Some(Ok(_)) => continue,
                    Some(Err(e)) => break Err(e.into()),
                };
                let mut replies = Vec::new();
                let mut decoder = DecoderV1::from(bytes.as_ref());
                for msg in MessageReader::new(&mut decoder) {
                    let Ok(msg) = msg else { break };
                    match msg {
                        Message::Sync(SyncMessage::SyncStep1(sv)) => {
                            let diff = room.awareness.lock().expect("awareness").doc().transact().encode_state_as_update_v1(&sv);
                            replies.push(Message::Sync(SyncMessage::SyncStep2(diff)).encode_v1());
                        }
                        Message::Sync(SyncMessage::SyncStep2(u) | SyncMessage::Update(u)) => {
                            if !authorization.editor {
                                continue;
                            }
                            let Ok(update) = Update::decode_v1(&u) else { continue };
                            // The socket's opening editor bit is only an upper
                            // bound. Current editor access is required for
                            // every persisted document mutation.
                            if !authorization.live.authorized("project:editor").await {
                                if !authorization.live.authorized("project:viewer").await {
                                    revoked = true;
                                    break 'session Ok(());
                                }
                                continue;
                            }
                            {
                                let aw = room.awareness.lock().expect("awareness");
                                let _ = aw.doc().transact_mut().apply_update(update);
                            }
                            room.send(id, &Message::Sync(SyncMessage::Update(u.clone())));
                            let kept = notes::append(
                                db,
                                room.project,
                                &u,
                                authorization.by,
                                &hub.origin,
                            )
                            .await?;
                            room.mine.lock().expect("mine").insert(kept);
                            room.seen.fetch_max(kept, Ordering::SeqCst);
                        }
                        Message::Awareness(update) => {
                            if !authorization.live.authorized("project:viewer").await {
                                revoked = true;
                                break 'session Ok(());
                            }
                            clients.extend(update.clients.keys().copied());
                            let _ = room.awareness.lock().expect("awareness").apply_update(update.clone());
                            room.send(id, &Message::Awareness(update.clone()));
                            let _ = notes::announce_awareness(db, room.project, &hub.origin, &BASE64.encode(&update.encode_v1())).await;
                        }
                        Message::AwarenessQuery => {
                            if let Ok(update) = room.awareness.lock().expect("awareness").update() {
                                replies.push(Message::Awareness(update).encode_v1());
                            }
                        }
                        Message::Auth(_) | Message::Custom(..) => {}
                    }
                }
                for r in replies {
                    socket.send(Ws::Binary(r.into())).await?;
                }
            }
            out = rx.recv() => match out {
                Ok((from, bytes)) if from != id => socket.send(Ws::Binary(bytes.to_vec().into())).await?,
                Ok(_) => {}
                // Too far behind: the client resyncs on its next connection.
                Err(broadcast::error::RecvError::Lagged(_)) => break Ok(()),
                Err(broadcast::error::RecvError::Closed) => break Ok(()),
            },
        }
    };
    // Its cursors go.
    if !clients.is_empty() {
        let gone = {
            let mut aw = room.awareness.lock().expect("awareness");
            for c in &clients {
                aw.remove_state(*c);
            }
            aw.update_with_clients(clients.iter().copied()).ok()
        };
        if let Some(gone) = gone {
            room.send(id, &Message::Awareness(gone.clone()));
            let _ = notes::announce_awareness(
                db,
                room.project,
                &hub.origin,
                &BASE64.encode(&gone.encode_v1()),
            )
            .await;
        }
    }
    if revoked {
        let _ = socket
            .send(Ws::Close(Some(CloseFrame {
                code: close_code::POLICY,
                reason: "notes authorization changed".into(),
            })))
            .await;
    }
    result
}
