//! `keyd`, the built-in DWFS key provider (§13.13), run on every
//! control-plane node when `[filesystem.keys] provider = "builtin"`.
//!
//! Each org has a KEK, generated here and kept in Postgres sealed with the
//! DWFS root key (secret `dwfs/root_key`), which nothing else holds. KEKs
//! never leave `keyd`: they wrap the orgs' OCKs and lineages' LMKs, which the
//! catalog stores and runners bring back to unwrap.
//!
//! Two sockets: `machined` forwards `dwfs-key/1` streams from runners to one
//! (each prefixed with the peer's endpoint ID, as for `anastro/api/1`), and
//! `apid` asks the other for new wrapped keys and org shreds. An unwrap needs
//! a lease token `apid` signed, for the runner whose connection it arrives
//! on; an RO lease gets the LMK alone (§13.13).

pub mod client;
mod crypto;
mod memory;
mod store;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anastro_agent_proto::dwfs_key::{
    GenerateKey, KeyKind, UnwrapRequest, UnwrapResponse, UnwrappedKey, WrappedKey,
};
use anastro_agent_proto::lease::{LeaseMode, LeaseSigner, LeaseVerifier};
use anastro_api_types::Problem;
use anastro_db::Db;
use anastro_iroh_transport::{EndpointId, Peer};
use anyhow::Context;
use axum::extract::{Path as UrlPath, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Extension, Json, Router};
use data_encoding::BASE64;
use time::OffsetDateTime;
use uuid::Uuid;

pub use crypto::Key;

/// How often orgs without a KEK get one: "when the org is created" (§13.13)
/// within this, whoever creates it.
const SWEEP: Duration = Duration::from_secs(5);

#[derive(clap::Args)]
pub struct Args {
    /// Postgres URL, as `apid`'s.
    #[arg(long, env = "ANASTRO_DATABASE_URL")]
    database_url: String,

    #[arg(long, env = "ANASTRO_DATABASE_PASSWORD_FILE")]
    database_password_file: Option<PathBuf>,

    /// The DWFS root key (`dwfs/root_key`: 32 bytes, hex). A systemd
    /// credential in production.
    #[arg(long, env = "ANASTRO_KEYD_ROOT_KEY_FILE")]
    root_key_file: PathBuf,

    /// The lease signing key (`dwfs/lease_signing_key`); only its public half
    /// is kept, to verify tokens with.
    #[arg(long, env = "ANASTRO_KEYD_LEASE_KEY_FILE")]
    lease_key_file: PathBuf,

    /// Where `machined` forwards `dwfs-key/1` streams. Only it may reach it:
    /// each stream's first line says which peer it came from.
    #[arg(long, env = "ANASTRO_KEYD_SOCKET")]
    socket: PathBuf,

    /// Where `apid` asks for new keys and shreds (mode 0660).
    #[arg(long, env = "ANASTRO_KEYD_ADMIN_SOCKET")]
    admin_socket: PathBuf,

    /// Run without locked memory, where it can't be: development only.
    #[arg(long)]
    allow_unlocked_memory: bool,
}

pub struct Keyd {
    db: Db,
    root: Key,
    verifier: LeaseVerifier,
}

impl Keyd {
    pub fn new(db: Db, root: Key, verifier: LeaseVerifier) -> Arc<Self> {
        Arc::new(Self { db, root, verifier })
    }

    /// The org's KEK, unsealed.
    async fn kek(&self, org: Uuid) -> Result<Key, KeyError> {
        match store::kek(&self.db, org).await? {
            store::Kek::Sealed {
                sealed,
                root_key_id,
            } => {
                if root_key_id != self.root.id() {
                    tracing::error!(%org, "the org's KEK is sealed with another root key");
                    return Err(KeyError::new(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "the org's KEK is sealed with another DWFS root key than this node's",
                    ));
                }
                let plain = self
                    .root
                    .open(&crypto::kek_aad(org), &sealed)
                    .ok_or_else(|| {
                        KeyError::new(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "the org's KEK won't open",
                        )
                    })?;
                Ok(Key::from_slice(&plain).expect("a KEK is 32 bytes"))
            }
            store::Kek::Shredded => Err(KeyError::new(StatusCode::GONE, "the org was shredded")),
            store::Kek::Missing => Err(KeyError::new(StatusCode::NOT_FOUND, "the org has no KEK")),
        }
    }

    /// The org's KEK, generated first if it has none.
    pub async fn ensure_kek(&self, org: Uuid) -> Result<Key, KeyError> {
        match self.kek(org).await {
            Err(e) if e.status == StatusCode::NOT_FOUND => {
                let kek = Key::random();
                let sealed = self.root.seal(&crypto::kek_aad(org), kek.bytes());
                match store::create(&self.db, org, &sealed, &self.root.id()).await? {
                    store::Created::New => {
                        tracing::info!(%org, "generated the org's KEK");
                        Ok(kek)
                    }
                    store::Created::Exists => self.kek(org).await,
                    store::Created::NoOrg => {
                        Err(KeyError::new(StatusCode::NOT_FOUND, "no such org"))
                    }
                }
            }
            other => other,
        }
    }

    /// Give every org that has none a KEK, and every DWFS org and lineage
    /// the catalog holds no wrapped OCK or LMK for one (§13.9), so a lease
    /// can hand them to its runner.
    pub async fn sweep(&self) -> Result<(), KeyError> {
        for org in store::orgs_without_kek(&self.db).await? {
            self.ensure_kek(org).await?;
        }
        let (orgs, lineages) = store::missing_keys(&self.db).await?;
        let wanted = orgs.into_iter().map(|o| (o, KeyKind::Ock, None)).chain(
            lineages
                .into_iter()
                .map(|(o, l)| (o, KeyKind::Lmk, Some(l))),
        );
        for (org, kind, lineage) in wanted {
            let kek = self.kek(org).await?;
            let key = Key::random();
            let sealed = kek.seal(&crypto::key_aad(org, kind, lineage), key.bytes());
            store::store_wrapped(&self.db, kind, lineage.unwrap_or(org), &sealed).await?;
            tracing::info!(%org, ?kind, ?lineage, "generated a key for the catalog");
        }
        Ok(())
    }

    /// RO tokens are online-authorized so revoking their source grant also
    /// revokes an already-issued token. RW tokens keep their epoch-based
    /// behavior and are checked by the catalog on write operations.
    async fn authorize_ro_lease(
        &self,
        claims: &anastro_agent_proto::lease::LeaseClaims,
    ) -> Result<bool, KeyError> {
        if claims.mode != LeaseMode::Ro {
            return Ok(true);
        }
        let (authorized,): (bool,) = sqlx::query_as(
            "select exists (select from dwfs.leases l \
             join dwfs.grants g on g.workspace_id = l.workspace_id and g.runner = l.runner \
             where l.id = $1 and l.org_id = $2 and l.workspace_id = $3 and l.lineage_id = $4 \
               and l.runner = $5 and l.mode = 'ro' and l.epoch = $6 \
               and l.grant_generation = $7 and l.grant_generation = g.generation \
               and l.released_at is null and l.expires_at > now() \
               and g.revoked_at is null and (g.expires_at is null or g.expires_at > now()))",
        )
        .bind(claims.lease)
        .bind(claims.org)
        .bind(claims.workspace)
        .bind(claims.lineage)
        .bind(&claims.runner)
        .bind(i64::try_from(claims.epoch).unwrap_or(i64::MAX))
        .bind(i64::try_from(claims.grant_generation).unwrap_or(i64::MAX))
        .fetch_one(self.db.pool())
        .await
        .map_err(KeyError::from)?;
        Ok(authorized)
    }
}

/// `dwfs-key/1`, for runners.
pub fn runner_app(keyd: Arc<Keyd>) -> Router {
    Router::new()
        .route("/v1/unwrap", post(unwrap))
        .with_state(keyd)
}

/// The local socket `apid` uses.
pub fn admin_app(keyd: Arc<Keyd>) -> Router {
    Router::new()
        .route("/v1/health", get(|| async { "ok" }))
        .route("/v1/orgs/{org}/keys", post(generate))
        .route("/v1/orgs/{org}/kek", delete(shred))
        .with_state(keyd)
}

async fn unwrap(
    State(keyd): State<Arc<Keyd>>,
    Extension(Peer(peer)): Extension<Peer>,
    Json(req): Json<UnwrapRequest>,
) -> Result<Json<UnwrapResponse>, KeyError> {
    let claims = keyd
        .verifier
        .verify(&req.token, OffsetDateTime::now_utc())
        .map_err(|e| {
            tracing::warn!(peer = %peer.fmt_short(), error = %e, "refused an unwrap");
            KeyError::new(StatusCode::UNAUTHORIZED, e.to_string())
        })?;
    if claims.runner.parse::<EndpointId>().ok() != Some(peer) {
        tracing::warn!(peer = %peer.fmt_short(), lease = %claims.lease, "refused an unwrap: the token is another runner's");
        return Err(KeyError::new(
            StatusCode::FORBIDDEN,
            "the lease token is bound to another runner",
        ));
    }
    if !keyd.authorize_ro_lease(&claims).await? {
        tracing::warn!(peer = %peer.fmt_short(), lease = %claims.lease, "refused an unwrap: the read-only lease is no longer authorized");
        return Err(KeyError::new(
            StatusCode::FORBIDDEN,
            "the read-only lease expired or its grant was revoked",
        ));
    }
    for k in &req.keys {
        match k.kind {
            KeyKind::Ock if claims.mode != LeaseMode::Rw => {
                return Err(KeyError::new(
                    StatusCode::FORBIDDEN,
                    "an RO lease gets no OCK (§13.13)",
                ));
            }
            KeyKind::Lmk if k.lineage != Some(claims.lineage) => {
                return Err(KeyError::new(
                    StatusCode::FORBIDDEN,
                    "the LMK isn't the lease's lineage's",
                ));
            }
            _ => {}
        }
    }
    let kek = keyd.kek(claims.org).await?;
    let keys = req
        .keys
        .iter()
        .map(|k| {
            let lineage = (k.kind == KeyKind::Lmk).then_some(claims.lineage);
            let sealed = BASE64.decode(k.wrapped.as_bytes()).map_err(|_| {
                KeyError::new(StatusCode::UNPROCESSABLE_ENTITY, "not a wrapped key")
            })?;
            let plain = kek
                .open(&crypto::key_aad(claims.org, k.kind, lineage), &sealed)
                .ok_or_else(|| {
                    KeyError::new(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "not a key of the lease's org and lineage",
                    )
                })?;
            Ok(UnwrappedKey {
                kind: k.kind,
                lineage,
                key: BASE64.encode(&plain),
            })
        })
        .collect::<Result<Vec<_>, KeyError>>()?;
    let kinds: Vec<KeyKind> = keys.iter().map(|k| k.kind).collect();
    store::log_unwrap(
        &keyd.db,
        claims.org,
        serde_json::json!({
            "lease": claims.lease,
            "runner": claims.runner,
            "workspace": claims.workspace,
            "lineage": claims.lineage,
            "mode": claims.mode,
            "epoch": claims.epoch,
            "kinds": kinds,
        }),
    )
    .await?;
    tracing::info!(org = %claims.org, lease = %claims.lease, runner = %peer.fmt_short(), ?kinds, "unwrapped keys");
    Ok(Json(UnwrapResponse { keys }))
}

async fn generate(
    State(keyd): State<Arc<Keyd>>,
    UrlPath(org): UrlPath<Uuid>,
    Json(req): Json<GenerateKey>,
) -> Result<Json<WrappedKey>, KeyError> {
    let lineage = match (req.kind, req.lineage) {
        (KeyKind::Lmk, None) => {
            return Err(KeyError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "an LMK needs its lineage",
            ));
        }
        (KeyKind::Ock, Some(_)) => {
            return Err(KeyError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "an OCK belongs to the org, not a lineage",
            ));
        }
        (_, lineage) => lineage,
    };
    let kek = keyd.ensure_kek(org).await?;
    let key = Key::random();
    let sealed = kek.seal(&crypto::key_aad(org, req.kind, lineage), key.bytes());
    Ok(Json(WrappedKey {
        kind: req.kind,
        lineage,
        wrapped: BASE64.encode(&sealed),
    }))
}

async fn shred(
    State(keyd): State<Arc<Keyd>>,
    UrlPath(org): UrlPath<Uuid>,
) -> Result<StatusCode, KeyError> {
    if store::shred(&keyd.db, org).await? {
        tracing::warn!(%org, "shredded the org's KEK");
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(KeyError::new(
            StatusCode::NOT_FOUND,
            "the org has no KEK, or it's shredded already",
        ))
    }
}

/// An error as RFC 9457 problem details.
#[derive(Debug)]
pub struct KeyError {
    pub status: StatusCode,
    pub detail: String,
}

impl KeyError {
    fn new(status: StatusCode, detail: impl Into<String>) -> Self {
        Self {
            status,
            detail: detail.into(),
        }
    }
}

impl std::fmt::Display for KeyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.status, self.detail)
    }
}

impl From<sqlx::Error> for KeyError {
    fn from(e: sqlx::Error) -> Self {
        tracing::error!(error = %e, "database");
        Self::new(StatusCode::SERVICE_UNAVAILABLE, "database unavailable")
    }
}

impl IntoResponse for KeyError {
    fn into_response(self) -> Response {
        let body = Problem {
            type_: "about:blank".into(),
            title: self.status.canonical_reason().unwrap_or("Error").into(),
            status: self.status.as_u16(),
            detail: Some(self.detail),
            instance: None,
        };
        (
            self.status,
            [(header::CONTENT_TYPE, "application/problem+json")],
            serde_json::to_string(&body).expect("problem serializes"),
        )
            .into_response()
    }
}

pub async fn run(args: Args, shutdown: impl Future<Output = ()>) -> anyhow::Result<()> {
    if let Err(e) = memory::lock() {
        if !args.allow_unlocked_memory {
            return Err(e.context("locking keyd's memory (§16.1)"));
        }
        tracing::warn!(
            error = format!("{e:#}"),
            "--allow-unlocked-memory: running unlocked"
        );
    }
    let root = Key::from_hex(&zeroize::Zeroizing::new(read_secret(&args.root_key_file)?))
        .context("dwfs/root_key isn't 32 bytes, hex")?;
    let verifier =
        LeaseSigner::from_hex(&zeroize::Zeroizing::new(read_secret(&args.lease_key_file)?))
            .context("dwfs/lease_signing_key")?
            .verifier();
    let password = args
        .database_password_file
        .as_deref()
        .map(read_secret)
        .transpose()?;
    let db = anastro_db::connect(&args.database_url, password.as_deref())
        .await
        .context("connecting to postgres")?;
    let keyd = Keyd::new(db, root, verifier);

    let forwarded = bind(&args.socket, 0o600)?;
    let admin = bind(&args.admin_socket, 0o660)?;
    tracing::info!(socket = %args.socket.display(), admin = %args.admin_socket.display(), "keyd serving dwfs-key/1");
    let tasks = [
        tokio::spawn(anastro_iroh_transport::serve_forwarded(
            forwarded,
            runner_app(keyd.clone()),
        )),
        tokio::spawn({
            let app = admin_app(keyd.clone());
            async move {
                if let Err(e) = axum::serve(admin, app).await {
                    tracing::error!(error = %e, "serving the admin socket");
                }
            }
        }),
        tokio::spawn({
            let keyd = keyd.clone();
            async move {
                loop {
                    if let Err(e) = keyd.sweep().await {
                        tracing::warn!(error = %e, "giving new orgs their KEKs");
                    }
                    tokio::time::sleep(SWEEP).await;
                }
            }
        }),
    ];
    shutdown.await;
    for t in tasks {
        t.abort();
    }
    Ok(())
}

fn read_secret(path: &Path) -> anyhow::Result<String> {
    Ok(std::fs::read_to_string(path)
        .with_context(|| format!("reading {}", path.display()))?
        .trim_end()
        .to_owned())
}

fn bind(path: &Path, mode: u32) -> anyhow::Result<tokio::net::UnixListener> {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("removing {}", path.display())),
    }
    let listener = tokio::net::UnixListener::bind(path)
        .with_context(|| format!("binding {}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    Ok(listener)
}
