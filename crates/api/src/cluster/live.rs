//! Live updates (docs/board-automation.md §2): one stream per org of hints
//! that something changed, by ID. A client refetches what a hint names with
//! its own credentials, so nothing travels here that its person couldn't
//! read anyway.
//!
//! Postgres announces changes on `anastro_live` (migration 0107); each apid
//! listens once and fans hints out to its streams, which send each only to
//! people who can view its project.

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use axum::Extension;
use axum::extract::{Path, State};
use axum::response::Sse;
use axum::response::sse::{Event, KeepAlive};
use futures::{Stream, StreamExt};
use serde::Deserialize;
use tokio::sync::{broadcast, watch};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use crate::auth::live::LiveAuthorization;
use crate::auth::resource::{self, Kind};
use crate::auth::{Principal, Resource};
use crate::{ApiError, AppState};

pub const CHANNEL: &str = "anastro_live";

/// How long a stream trusts what it learned of a person's project role.
const ROLE_TTL: Duration = Duration::from_secs(60);

/// What `anastro_live` carries.
#[derive(Debug, Clone, Deserialize)]
pub struct Hint {
    pub kind: String,
    pub project: Uuid,
    #[serde(default)]
    pub ids: Vec<Uuid>,
    /// For `thread-state`: whose.
    #[serde(default)]
    pub user: Option<Uuid>,
}

/// This apid's listener and its streams' channel.
pub struct LiveHub {
    tx: broadcast::Sender<Arc<Hint>>,
    started: AtomicBool,
    /// Whether the listener is subscribed to `anastro_live`: a stream says
    /// `ready` only then, so nothing committed after it goes unheard.
    listening: watch::Sender<bool>,
}

impl Default for LiveHub {
    fn default() -> Self {
        Self {
            tx: broadcast::channel(1024).0,
            started: AtomicBool::new(false),
            listening: watch::Sender::new(false),
        }
    }
}

impl LiveHub {
    fn subscribe(&self, app: &AppState) -> (broadcast::Receiver<Arc<Hint>>, watch::Receiver<bool>) {
        let rx = self.tx.subscribe();
        if !self.started.swap(true, Ordering::SeqCst) {
            let app = app.clone();
            tokio::spawn(async move {
                loop {
                    if let Err(e) = relay(&app).await {
                        tracing::warn!(error = %e, "listening for live hints; again in a second");
                    }
                    app.live.listening.send_replace(false);
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            });
        }
        (rx, self.listening.subscribe())
    }
}

async fn relay(app: &AppState) -> Result<(), sqlx::Error> {
    let Some(db) = app.db.as_ref() else {
        return Ok(());
    };
    let mut listener = sqlx::postgres::PgListener::connect_with(db.pool()).await?;
    listener.listen(CHANNEL).await?;
    app.live.listening.send_replace(true);
    loop {
        let n = listener.recv().await?;
        if let Ok(h) = serde_json::from_str::<Hint>(n.payload()) {
            let _ = app.live.tx.send(Arc::new(h));
        }
    }
}

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(org_events))
}

/// What changed in the org's projects, as server-sent events whose names
/// are the hint's kind (`board`, `threads`, `thread-state`,
/// `pull-requests`, `triggers`) and whose data is `{project, ids}`: what to
/// refetch. Only projects the caller can view; `thread-state` only for the
/// caller. An event `ready` opens the stream, and `lagged` says hints were
/// lost, so the client should refetch everything.
#[utoipa::path(
    get,
    path = "/v1/orgs/{org}/events",
    tag = "orgs",
    operation_id = "org_events",
    extensions(
        ("x-roles" = json!(["org:viewer"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(("org" = Uuid, Path)),
    responses((status = 200, content_type = "text/event-stream", description = "Hints of what changed", body = String))
)]
async fn org_events(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(org): Extension<Resource>,
    Path(_org): Path<Uuid>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    let db = super::db(&state)?.clone();
    let (rx, mut listening) = state.live.subscribe(&state);
    let authorization = LiveAuthorization::new(&state, &principal, org);
    let me = match &principal {
        Principal::User { id, .. } => Some(*id),
        _ => None,
    };
    let viewer = Viewer {
        db,
        principal,
        org: org.id,
        roles: HashMap::new(),
    };
    let ready = futures::stream::once(async move {
        let _ = listening.wait_for(|l| *l).await;
        Ok(Event::default().event("ready").data("{}"))
    });
    let hints = futures::stream::unfold((rx, viewer), move |(mut rx, mut viewer)| async move {
        loop {
            match rx.recv().await {
                Ok(h) => {
                    // A person's own hints: their thread state and their board notices.
                    let own = matches!(h.kind.as_str(), "thread-state" | "notices");
                    if own && (me.is_none() || h.user != me) {
                        continue;
                    }
                    // A notice may be about a project they can't see any more (a trigger of theirs).
                    if h.kind != "notices" && !viewer.sees(h.project).await {
                        continue;
                    }
                    let data = serde_json::json!({ "project": h.project, "ids": h.ids });
                    return Some((
                        Ok(Event::default().event(&h.kind).data(data.to_string())),
                        (rx, viewer),
                    ));
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    return Some((
                        Ok(Event::default().event("lagged").data("{}")),
                        (rx, viewer),
                    ));
                }
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    });
    let stream = ready.chain(hints).take_until(async move {
        authorization.cancelled("org:viewer").await;
    });
    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(25))))
}

/// Whether a stream's person can view a project, cached a minute.
struct Viewer {
    db: anastro_db::Db,
    principal: Principal,
    org: Uuid,
    roles: HashMap<Uuid, (bool, Instant)>,
}

impl Viewer {
    async fn sees(&mut self, project: Uuid) -> bool {
        if let Some((sees, at)) = self.roles.get(&project)
            && at.elapsed() < ROLE_TTL
        {
            return *sees;
        }
        let sees = match resource::resolve(&self.db, Kind::Project, &project.to_string()).await {
            Ok(Some(r)) if r.org == self.org && r.assistant_of.is_none() => {
                resource::access(&self.db, &self.principal, &r)
                    .await
                    .is_ok_and(|a| a.has("project:viewer"))
            }
            _ => false,
        };
        self.roles.insert(project, (sees, Instant::now()));
        sees
    }
}
