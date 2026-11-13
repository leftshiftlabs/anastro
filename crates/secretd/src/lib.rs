//! `secretd` (§2.1, §8.2): holds the cluster KEK in memory and serves the
//! cluster secret store to local consumers over a Unix socket, which only
//! root and its group (`apid`'s user is in it) can reach. Values are sealed
//! here before they're written to Postgres and opened here after they're
//! read: nothing else holds the KEK, and no DEK leaves this process.
//!
//! Every write, read and reveal is an event (§18.7), recorded before the
//! value is handed over. `x-anastro-by` names who it's for (`apid` passes
//! its caller); without it, the connecting user's uid.

pub mod client;
mod crypto;
mod memory;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anastro_api_types::Problem;
use anastro_api_types::secrets::{
    RekeyStatus, RevealSecret, RotateSecret, SecretPath, SecretValue, SetSecret, StoredSecret,
};
use anastro_db::Db;
use anastro_db::secrets as store;
use anyhow::Context;
use axum::extract::connect_info::{ConnectInfo, Connected};
use axum::extract::{FromRequestParts, Query, State};
use axum::http::request::Parts;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use zeroize::Zeroizing;

pub use crypto::Key;

/// Largest value the store takes: keys, tokens and certificates, not files.
pub const MAX_VALUE: usize = 64 << 10;
/// Most consumers a secret names.
const MAX_CONSUMERS: usize = 32;
/// Versions re-wrapped per query during a rekey.
const REKEY_BATCH: i64 = 256;

#[derive(clap::Args)]
pub struct Args {
    /// Postgres URL, as `apid`'s.
    #[arg(long, env = "ANASTRO_DATABASE_URL")]
    database_url: String,

    #[arg(long, env = "ANASTRO_DATABASE_PASSWORD_FILE")]
    database_password_file: Option<PathBuf>,

    /// The cluster KEK (`secrets/kek`: 32 bytes, hex). A systemd credential
    /// in production.
    #[arg(long, env = "ANASTRO_SECRETD_KEK_FILE")]
    kek_file: PathBuf,

    /// The KEK before a rekey (`secrets/kek_previous`, §8.3): data keys it
    /// wrapped still open, and are re-wrapped with the KEK at start and on
    /// `POST /v1/rekey`.
    #[arg(long, env = "ANASTRO_SECRETD_PREVIOUS_KEK_FILE")]
    previous_kek_file: Option<PathBuf>,

    /// Where local consumers reach it (mode 0660: root and its group).
    #[arg(long, env = "ANASTRO_SECRETD_SOCKET")]
    socket: PathBuf,

    /// Run without locked memory, where it can't be: development only.
    #[arg(long)]
    allow_unlocked_memory: bool,
}

pub struct Secretd {
    db: Db,
    kek: Key,
    previous: Option<Key>,
}

impl Secretd {
    pub fn new(db: Db, kek: Key, previous: Option<Key>) -> Arc<Self> {
        Arc::new(Self { db, kek, previous })
    }

    /// The KEK that wrapped `sealed`'s DEK, if this node holds it.
    fn kek_for(&self, sealed: &store::Sealed) -> Result<&Key, Error> {
        if sealed.kek_id == self.kek.id() {
            return Ok(&self.kek);
        }
        match &self.previous {
            Some(p) if sealed.kek_id == p.id() => Ok(p),
            _ => Err(Error::new(
                StatusCode::SERVICE_UNAVAILABLE,
                format!(
                    "it's wrapped by a KEK this node doesn't hold ({}); unseal it with the bundle's",
                    hex(&sealed.kek_id)
                ),
            )),
        }
    }

    async fn open(
        &self,
        path: &str,
        version: Option<i32>,
    ) -> Result<(i32, Zeroizing<Vec<u8>>), Error> {
        let stored = store::get(&self.db, path, version)
            .await?
            .ok_or_else(|| Error::new(StatusCode::NOT_FOUND, format!("no secret {path}")))?;
        let v = stored.entry.version;
        let plain = crypto::open(self.kek_for(&stored.sealed)?, path, v, &stored.sealed)
            .ok_or_else(|| {
                tracing::error!(path, version = v, "a secret won't open");
                Error::new(StatusCode::INTERNAL_SERVER_ERROR, "the secret won't open")
            })?;
        Ok((v, plain))
    }

    async fn write(
        &self,
        path: &str,
        value: &[u8],
        consumers: Option<&[String]>,
        by: &str,
        rotate: bool,
    ) -> Result<StoredSecret, Error> {
        let entry = store::put(&self.db, path, consumers, by, rotate, |version| {
            crypto::seal(&self.kek, path, version, value)
        })
        .await?;
        tracing::info!(path, version = entry.version, by, rotate, "wrote a secret");
        Ok(stored(entry))
    }

    /// Re-wrap every DEK the previous KEK wrapped with the KEK (§8.3). Each
    /// row changes only if it's still the previous KEK's, so every node may
    /// run this at once.
    pub async fn rekey(&self, by: &str) -> Result<RekeyStatus, Error> {
        let id = self.kek.id();
        let mut rewrapped = 0;
        if let Some(prev) = &self.previous {
            let prev_id = prev.id();
            loop {
                let batch = store::wrapped_by(&self.db, &prev_id, REKEY_BATCH).await?;
                if batch.is_empty() {
                    break;
                }
                for (path, version, wrapped) in batch {
                    let new = crypto::rewrap(prev, &self.kek, &path, version, &wrapped)
                        .ok_or_else(|| {
                            tracing::error!(
                                path,
                                version,
                                "a DEK won't open under the previous KEK"
                            );
                            Error::new(
                                StatusCode::INTERNAL_SERVER_ERROR,
                                format!("{path} v{version}: its data key won't open"),
                            )
                        })?;
                    if store::rewrap(&self.db, &path, version, &prev_id, &new, &id).await? {
                        rewrapped += 1;
                    }
                }
            }
        }
        let remaining = store::kek_counts(&self.db)
            .await?
            .into_iter()
            .filter(|(k, _)| *k != id)
            .map(|(_, n)| n as u64)
            .sum();
        if rewrapped > 0 {
            store::record_rekey(&self.db, &hex(&id), rewrapped, by).await?;
            tracing::info!(rewrapped, remaining, "re-wrapped data keys with the KEK");
        }
        Ok(RekeyStatus {
            kek: hex(&id),
            previous: self.previous.as_ref().map(|p| hex(&p.id())),
            rewrapped,
            remaining,
        })
    }
}

fn hex(b: &[u8]) -> String {
    data_encoding::HEXLOWER.encode(b)
}

fn stored(e: store::Entry) -> StoredSecret {
    StoredSecret {
        path: e.path,
        version: e.version,
        consumers: e.consumers,
        created_at: e.created_at,
        rotated_at: e.rotated_at,
    }
}

pub fn app(secretd: Arc<Secretd>) -> Router {
    Router::new()
        .route(
            "/v1/health",
            get(|State(s): State<Arc<Secretd>>| async move {
                Json(serde_json::json!({ "kek": hex(&s.kek.id()) }))
            }),
        )
        .route("/v1/secrets", get(list).put(set).delete(remove))
        .route("/v1/secrets/rotate", post(rotate))
        .route("/v1/secrets/reveal", post(reveal))
        .route("/v1/secrets/value", get(read))
        .route("/v1/rekey", post(rekey))
        .route(
            "/v1/consumer-rollout",
            post(claim_rollout).delete(release_rollout),
        )
        .route("/v1/consumer-rollout/pin", post(pin_rollout))
        .with_state(secretd)
}

/// The connecting process's uid, from the socket (`SO_PEERCRED`).
#[derive(Debug, Clone, Copy)]
pub struct Caller {
    uid: Option<u32>,
}

impl Connected<axum::serve::IncomingStream<'_, tokio::net::UnixListener>> for Caller {
    fn connect_info(stream: axum::serve::IncomingStream<'_, tokio::net::UnixListener>) -> Self {
        Self {
            uid: stream.io().peer_cred().ok().map(|c| c.uid()),
        }
    }
}

/// Who a request is for: `x-anastro-by`, else the caller's uid.
struct By(String);

impl<S: Send + Sync> FromRequestParts<S> for By {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Error> {
        if let Some(by) = parts.headers.get("x-anastro-by") {
            let by = by
                .to_str()
                .ok()
                .filter(|b| !b.is_empty() && b.len() <= 200)
                .ok_or_else(|| Error::new(StatusCode::BAD_REQUEST, "a bad x-anastro-by"))?;
            return Ok(Self(by.to_owned()));
        }
        let uid = parts
            .extensions
            .get::<ConnectInfo<Caller>>()
            .and_then(|c| c.0.uid);
        Ok(Self(
            uid.map_or_else(|| "local".into(), |u| format!("uid:{u}")),
        ))
    }
}

fn check_path(path: &str) -> Result<(), Error> {
    let ok = !path.is_empty()
        && path.len() <= 200
        && path.split('/').all(|seg| {
            !seg.is_empty()
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        });
    if ok {
        Ok(())
    } else {
        Err(Error::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!(
                "invalid secret path {path:?}: lowercase letters, digits, _ and -, separated by /"
            ),
        ))
    }
}

fn check_value(value: &str) -> Result<(), Error> {
    if value.is_empty() || value.len() > MAX_VALUE {
        return Err(Error::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("a value is 1 byte to {} KiB", MAX_VALUE >> 10),
        ));
    }
    Ok(())
}

fn check_consumers(consumers: &[String]) -> Result<(), Error> {
    let ok = consumers.len() <= MAX_CONSUMERS
        && consumers.iter().all(|c| {
            !c.is_empty()
                && c.len() <= 64
                && c.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'@'))
        });
    if ok {
        Ok(())
    } else {
        Err(Error::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "consumers are service names, e.g. apid or cloudflared",
        ))
    }
}

async fn list(State(s): State<Arc<Secretd>>) -> Result<Json<Vec<StoredSecret>>, Error> {
    Ok(Json(
        store::list(&s.db).await?.into_iter().map(stored).collect(),
    ))
}

async fn set(
    State(s): State<Arc<Secretd>>,
    By(by): By,
    Json(req): Json<SetSecret>,
) -> Result<Json<StoredSecret>, Error> {
    check_path(&req.path)?;
    check_value(&req.value)?;
    if let Some(c) = &req.consumers {
        check_consumers(c)?;
    }
    let value = Zeroizing::new(req.value);
    Ok(Json(
        s.write(
            &req.path,
            value.as_bytes(),
            req.consumers.as_deref(),
            &by,
            false,
        )
        .await?,
    ))
}

async fn rotate(
    State(s): State<Arc<Secretd>>,
    By(by): By,
    Json(req): Json<RotateSecret>,
) -> Result<Json<StoredSecret>, Error> {
    check_path(&req.path)?;
    if store::get(&s.db, &req.path, None).await?.is_none() {
        return Err(Error::new(
            StatusCode::NOT_FOUND,
            format!("no secret {}; set it first", req.path),
        ));
    }
    let value = match req.value {
        Some(v) => {
            check_value(&v)?;
            Zeroizing::new(v)
        }
        None => crypto::random_hex(),
    };
    Ok(Json(
        s.write(&req.path, value.as_bytes(), None, &by, true)
            .await?,
    ))
}

async fn reveal_or_read(
    s: &Secretd,
    path: &str,
    version: Option<i32>,
    by: &str,
    reveal: bool,
) -> Result<Json<SecretValue>, Error> {
    check_path(path)?;
    let (version, plain) = s.open(path, version).await?;
    let value = String::from_utf8(plain.to_vec())
        .map_err(|_| Error::new(StatusCode::INTERNAL_SERVER_ERROR, "the value isn't UTF-8"))?;
    // Recorded before it's handed over: no record, no value.
    store::record_read(&s.db, path, version, by, reveal).await?;
    tracing::info!(path, version, by, reveal, "handed over a secret");
    Ok(Json(SecretValue {
        path: path.to_owned(),
        version,
        value,
    }))
}

/// An operator reading a value (`anastroctl cluster secret get --reveal`).
async fn reveal(
    State(s): State<Arc<Secretd>>,
    By(by): By,
    Json(req): Json<RevealSecret>,
) -> Result<Json<SecretValue>, Error> {
    reveal_or_read(&s, &req.path, req.version, &by, true).await
}

/// A local consumer reading a value it runs with.
async fn read(
    State(s): State<Arc<Secretd>>,
    By(by): By,
    Query(q): Query<RevealSecret>,
) -> Result<Json<SecretValue>, Error> {
    reveal_or_read(&s, &q.path, q.version, &by, false).await
}

async fn remove(
    State(s): State<Arc<Secretd>>,
    By(by): By,
    Query(q): Query<SecretPath>,
) -> Result<StatusCode, Error> {
    check_path(&q.path)?;
    if store::remove(&s.db, &q.path, &by).await? {
        tracing::info!(path = q.path, by, "removed a secret");
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(Error::new(
            StatusCode::NOT_FOUND,
            format!("no secret {}", q.path),
        ))
    }
}

// Local machined callers coordinate rolling reloads across control-plane nodes.
async fn claim_rollout(
    State(s): State<Arc<Secretd>>,
    Json(node): Json<String>,
) -> Result<Json<bool>, Error> {
    if node.is_empty() || node.len() > 200 {
        return Err(Error::new(StatusCode::BAD_REQUEST, "invalid node"));
    }
    let claimed = sqlx::query("insert into secrets.consumer_rollout (node, expires_at) values ($1, now() + interval '2 minutes') on conflict (singleton) do update set node=excluded.node, expires_at=greatest(secrets.consumer_rollout.expires_at, excluded.expires_at) where secrets.consumer_rollout.expires_at < now() or secrets.consumer_rollout.node=excluded.node")
        .bind(node).execute(&mut *s.db.write().await?).await?.rows_affected() > 0;
    Ok(Json(claimed))
}
async fn pin_rollout(
    State(s): State<Arc<Secretd>>,
    Json(node): Json<String>,
) -> Result<Json<bool>, Error> {
    let pinned = sqlx::query("update secrets.consumer_rollout set expires_at='infinity'::timestamptz where node=$1 and expires_at>now()")
        .bind(node).execute(&mut *s.db.write().await?).await?.rows_affected() > 0;
    Ok(Json(pinned))
}
async fn release_rollout(
    State(s): State<Arc<Secretd>>,
    Json(node): Json<String>,
) -> Result<StatusCode, Error> {
    sqlx::query("delete from secrets.consumer_rollout where node=$1")
        .bind(node)
        .execute(&mut *s.db.write().await?)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn rekey(State(s): State<Arc<Secretd>>, By(by): By) -> Result<Json<RekeyStatus>, Error> {
    Ok(Json(s.rekey(&by).await?))
}

/// An error as RFC 9457 problem details.
#[derive(Debug)]
pub struct Error {
    pub status: StatusCode,
    pub detail: String,
}

impl Error {
    fn new(status: StatusCode, detail: impl Into<String>) -> Self {
        Self {
            status,
            detail: detail.into(),
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.status, self.detail)
    }
}

impl From<sqlx::Error> for Error {
    fn from(e: sqlx::Error) -> Self {
        tracing::error!(error = %e, "database");
        Self::new(StatusCode::SERVICE_UNAVAILABLE, "database unavailable")
    }
}

impl IntoResponse for Error {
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

fn read_key(path: &Path, what: &str) -> anyhow::Result<Key> {
    let text = Zeroizing::new(
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?,
    );
    Key::from_hex(&text).with_context(|| format!("{what} isn't 32 bytes, hex"))
}

/// Serve `app` on a Unix socket at `path`, mode 0660, telling each request
/// who connected.
pub async fn serve(path: &Path, secretd: Arc<Secretd>) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("removing {}", path.display())),
    }
    let listener = tokio::net::UnixListener::bind(path)
        .with_context(|| format!("binding {}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o660))?;
    axum::serve(
        listener,
        app(secretd).into_make_service_with_connect_info::<Caller>(),
    )
    .await?;
    Ok(())
}

pub async fn run(args: Args, shutdown: impl Future<Output = ()>) -> anyhow::Result<()> {
    if let Err(e) = memory::lock() {
        if !args.allow_unlocked_memory {
            return Err(e.context("locking secretd's memory (§16.1)"));
        }
        tracing::warn!(
            error = format!("{e:#}"),
            "--allow-unlocked-memory: running unlocked"
        );
    }
    let kek = read_key(&args.kek_file, "secrets/kek")?;
    let previous = args
        .previous_kek_file
        .as_deref()
        .map(|p| read_key(p, "secrets/kek_previous"))
        .transpose()?;
    let password = args
        .database_password_file
        .as_deref()
        .map(|p| {
            std::fs::read_to_string(p)
                .map(|s| s.trim_end().to_owned())
                .with_context(|| format!("reading {}", p.display()))
        })
        .transpose()?;
    let db = anastro_db::connect(&args.database_url, password.as_deref())
        .await
        .context("connecting to postgres")?;
    let secretd = Secretd::new(db, kek, previous);
    tracing::info!(socket = %args.socket.display(), kek = hex(&secretd.kek.id()), rekeying = secretd.previous.is_some(), "secretd serving the cluster secret store");
    let rekey = secretd.previous.is_some().then(|| {
        let secretd = secretd.clone();
        tokio::spawn(async move {
            match secretd.rekey("secretd").await {
                Ok(s) => tracing::info!(?s, "rekey pass at start"),
                Err(e) => tracing::warn!(error = %e, "rekey pass at start"),
            }
        })
    });
    tokio::select! {
        r = serve(&args.socket, secretd) => r?,
        () = shutdown => {}
    }
    if let Some(t) = rekey {
        t.abort();
    }
    Ok(())
}
