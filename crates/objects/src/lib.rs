//! `anastrod objects`: the gateway in front of Garage for a `garage`
//! workspaces store (§12.5). It checks each S3 request's signature against
//! the credentials derived from the store's gateway key, lets each do only
//! what it may (readers read their org, presigned URLs store a DWFS object
//! once), and passes the request on to the local Garage signed with
//! Garage's own key, which never leaves the storage node.

mod admin;
mod prepare;

use std::collections::HashSet;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll};
use std::time::Duration;

use anastro_config::GARAGE_REGION;
use anastro_db::Db;
use anastro_db::object_quota::{self, ObjectKind, Reservation, Reserved};
use anastro_objstore::garage::{self, Access, GatewayKey, PutObject};
use anastro_objstore::sigv4::{self, Incoming, Refused};
use anyhow::Context;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::header::{CONTENT_LENGTH, LOCATION, TRAILER, TRANSFER_ENCODING, UPGRADE};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures::{Stream, StreamExt, TryStreamExt};
use http_body::{Frame, SizeHint};
use object_store::ObjectStore;
use object_store::aws::AmazonS3Builder;
use object_store::path::Path as ObjectPath;
use quick_xml::Reader;
use quick_xml::XmlVersion;
use quick_xml::events::Event;
use quick_xml::name::QName;
use serde::Deserialize;
use sqlx::Row;
use tempfile::TempPath;
use time::OffsetDateTime;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;

pub use admin::LayoutArgs;
pub use prepare::{PrepareArgs, prepare};

pub const DEFAULT_CONNECTIONS: usize = 128;
const MAX_UPSTREAM_RESPONSE_HEADERS: usize = 64;
const MAX_UPSTREAM_RESPONSE_HEADER_BYTES: usize = 32 * 1024;

#[derive(clap::Args, Debug)]
pub struct Args {
    /// The `[storage.<name>]` this gateway serves.
    #[arg(long, env = "ANASTRO_OBJECTS_STORE", default_value = "workspaces")]
    pub store: String,
    /// The socket `machined` hands `anastro/objects/1` streams to, each
    /// with the line naming its peer.
    #[arg(
        long,
        env = "ANASTRO_OBJECTS_SOCKET",
        default_value = "/run/anastro-objects/gateway.sock"
    )]
    pub socket: PathBuf,
    /// The endpoints that may use the gateway, one per line: the nodes the
    /// signed config names, which `machined` keeps current. Unset, none.
    #[arg(long, env = "ANASTRO_OBJECTS_NODES")]
    pub nodes: Option<PathBuf>,
    /// Explicit unauthenticated TCP listener besides the socket, with tight
    /// pre-HTTP admission. Intended for tests.
    #[arg(long, env = "ANASTRO_OBJECTS_LISTEN")]
    pub listen: Option<SocketAddr>,
    /// The store's gateway key and Garage's key, RPC secret and admin token,
    /// as files `storage/<store>/<name>` or credentials `storage.<store>.<name>`.
    #[arg(
        long,
        env = "ANASTRO_OBJECTS_SECRETS",
        default_value = "/run/anastro-secrets"
    )]
    pub secrets: PathBuf,
    /// The local Garage's S3 API.
    #[arg(
        long,
        env = "ANASTRO_OBJECTS_GARAGE",
        default_value = "http://127.0.0.1:3900"
    )]
    pub garage: String,
    /// Secure temporary directory for streamed, verified PUTs.
    #[arg(
        long,
        env = "ANASTRO_OBJECTS_SPOOL",
        default_value = "/run/anastro-objects/spool"
    )]
    pub spool: PathBuf,
    /// Largest DWFS pack accepted by the gateway.
    #[arg(long, env = "ANASTRO_OBJECTS_MAX_PACK_PUT", default_value_t = 16 << 20)]
    pub max_pack_put: u32,
    /// Largest DWFS snapshot accepted by the gateway.
    #[arg(long, env = "ANASTRO_OBJECTS_MAX_SNAPSHOT_PUT", default_value_t = 64 << 20)]
    pub max_snapshot_put: u32,
    /// Largest non-DWFS request body forwarded to Garage.
    #[arg(long, env = "ANASTRO_OBJECTS_MAX_OTHER_BODY", default_value_t = 16 << 20)]
    pub max_other_body: u32,
    /// Bytes reserved across bodies being read or forwarded.
    #[arg(long, env = "ANASTRO_OBJECTS_BODY_BUDGET", default_value_t = 256 << 20)]
    pub body_budget: u32,
    /// HTTP connections admitted across the Unix and explicit TCP listeners.
    #[arg(
        long,
        env = "ANASTRO_OBJECTS_CONNECTIONS",
        default_value_t = DEFAULT_CONNECTIONS
    )]
    pub connections: usize,
    /// Requests kept in flight through their downstream response.
    #[arg(long, env = "ANASTRO_OBJECTS_REQUESTS", default_value_t = 64)]
    pub requests: usize,
    #[arg(long, env = "ANASTRO_OBJECTS_HEADER_TIMEOUT_SECS", default_value_t = 5)]
    pub header_timeout_secs: u64,
    #[arg(long, env = "ANASTRO_OBJECTS_BODY_IDLE_SECS", default_value_t = 15)]
    pub body_idle_secs: u64,
    #[arg(
        long,
        env = "ANASTRO_OBJECTS_REQUEST_TIMEOUT_SECS",
        default_value_t = 120
    )]
    pub request_timeout_secs: u64,
    #[arg(
        long,
        env = "ANASTRO_OBJECTS_UPSTREAM_TIMEOUT_SECS",
        default_value_t = 30
    )]
    pub upstream_timeout_secs: u64,
    #[arg(long, env = "ANASTRO_OBJECTS_RESPONSE_IDLE_SECS", default_value_t = 15)]
    pub response_idle_secs: u64,
    #[arg(long, env = "ANASTRO_OBJECTS_WRITE_TIMEOUT_SECS", default_value_t = 15)]
    pub write_timeout_secs: u64,
    /// Postgres, which serializes put-once writes across every gateway.
    #[arg(long, env = "ANASTRO_DATABASE_URL")]
    pub database_url: String,
    /// The `anastro` database role's password, on an HA cluster.
    #[arg(long, env = "ANASTRO_DATABASE_PASSWORD_FILE")]
    pub database_password_file: Option<PathBuf>,
    /// Bound a Garage operation while its Postgres reservation is held.
    #[arg(
        long,
        env = "ANASTRO_OBJECTS_PUT_ONCE_TIMEOUT_SECS",
        default_value_t = 600
    )]
    pub put_once_timeout_secs: u64,
    /// Durable stored-byte limit for each organization.
    #[arg(
        long,
        env = "ANASTRO_OBJECTS_ORG_QUOTA_BYTES",
        default_value_t = anastro_config::DEFAULT_GARAGE_ORG_QUOTA_BYTES
    )]
    pub org_quota_bytes: u64,
    #[command(flatten)]
    pub layout: admin::LayoutArgs,
}

/// Garage's S3 API and the key the gateway signs with there.
#[derive(Clone)]
pub struct Upstream {
    pub endpoint: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    /// Monotonic bundle generation. Garage stores the accepted generation in
    /// the managed key's name, so stale rendered credentials cannot recreate
    /// an identity deleted by a newer rollout.
    pub generation: u64,
}

impl Upstream {
    fn host(&self) -> &str {
        self.endpoint
            .split_once("://")
            .map_or(self.endpoint.as_str(), |(_, h)| h)
            .trim_end_matches('/')
    }
}

pub struct Gateway {
    store: String,
    bucket: String,
    key: GatewayKey,
    previous_key: Option<(GatewayKey, OffsetDateTime)>,
    upstream: Upstream,
    http: reqwest::Client,
    db: anastro_db::Db,
    put_once_timeout: Duration,
    limits: Limits,
    spool: PathBuf,
    connections: Arc<Semaphore>,
    requests: Arc<Semaphore>,
    bodies: Arc<Semaphore>,
    accounting: Option<Accounting>,
}

#[derive(Clone)]
struct Accounting {
    db: Db,
    quota: u64,
    lease: Duration,
}

const UPLOAD_LEASE: Duration = Duration::from_secs(60);
const RECONCILE_LOCK: i64 = 0x616e_6f62_6a71_756f;

#[derive(Debug, Clone)]
pub struct Limits {
    pub max_pack_put: u32,
    pub max_snapshot_put: u32,
    pub max_other_body: u32,
    pub body_budget: u32,
    pub connections: usize,
    pub requests: usize,
    pub header_timeout: Duration,
    pub body_idle: Duration,
    pub request_timeout: Duration,
    pub upstream_timeout: Duration,
    pub response_idle: Duration,
    pub write_timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_pack_put: 16 << 20,
            max_snapshot_put: 64 << 20,
            max_other_body: 16 << 20,
            body_budget: 256 << 20,
            connections: DEFAULT_CONNECTIONS,
            requests: 64,
            header_timeout: Duration::from_secs(5),
            body_idle: Duration::from_secs(15),
            request_timeout: Duration::from_secs(120),
            upstream_timeout: Duration::from_secs(30),
            response_idle: Duration::from_secs(15),
            write_timeout: Duration::from_secs(15),
        }
    }
}

impl Gateway {
    pub fn new(
        store: &str,
        key: GatewayKey,
        upstream: Upstream,
        db: anastro_db::Db,
        limits: Limits,
        spool: PathBuf,
        put_once_timeout: Duration,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(limits.connections > 0, "connections must be nonzero");
        anyhow::ensure!(limits.requests > 0, "requests must be nonzero");
        anyhow::ensure!(limits.body_budget > 0, "body budget must be nonzero");
        anyhow::ensure!(
            limits.max_pack_put <= limits.body_budget
                && limits.max_snapshot_put <= limits.body_budget
                && limits.max_other_body <= limits.body_budget,
            "each body limit must fit in the aggregate body budget"
        );
        prepare_spool(&spool)?;
        let http = reqwest::Client::builder()
            // Every request carries Garage's long-lived SigV4 credential. A
            // redirect, proxy, or retry must not replay it anywhere else.
            .redirect(reqwest::redirect::Policy::none())
            .referer(false)
            .no_proxy()
            .retry(reqwest::retry::never())
            .http1_only()
            .http1_max_headers(MAX_UPSTREAM_RESPONSE_HEADERS)
            .http1_allow_obsolete_multiline_headers_in_responses(false)
            .http1_ignore_invalid_headers_in_responses(false)
            .http1_allow_spaces_after_header_name_in_responses(false)
            .connect_timeout(limits.upstream_timeout)
            .build()
            .context("building the Garage HTTP client")?;
        Ok(Self {
            store: store.into(),
            bucket: anastro_config::garage_bucket(store),
            key,
            previous_key: None,
            upstream,
            http,
            db,
            put_once_timeout,
            connections: Arc::new(Semaphore::new(limits.connections)),
            requests: Arc::new(Semaphore::new(limits.requests)),
            bodies: Arc::new(Semaphore::new(limits.body_budget as usize)),
            limits,
            spool,
            accounting: None,
        })
    }

    pub fn new_accounted(
        store: &str,
        key: GatewayKey,
        upstream: Upstream,
        db: Db,
        limits: Limits,
        spool: PathBuf,
        put_once_timeout: Duration,
        quota: u64,
    ) -> anyhow::Result<Self> {
        Self::new(
            store,
            key,
            upstream,
            db.clone(),
            limits,
            spool,
            put_once_timeout,
        )
        .map(|mut gateway| {
            gateway.accounting = Some(Accounting {
                db,
                quota,
                lease: UPLOAD_LEASE,
            });
            gateway
        })
    }

    pub fn with_previous_key(mut self, key: GatewayKey, until: OffsetDateTime) -> Self {
        self.previous_key = Some((key, until));
        self
    }

    pub fn router(self: Arc<Self>) -> axum::Router {
        axum::Router::new().fallback(handle).with_state(self)
    }

    fn admission(
        &self,
        admit_peer: impl Fn(anastro_iroh_transport::Peer) -> bool + Send + Sync + 'static,
    ) -> anastro_iroh_transport::HttpAdmission {
        anastro_iroh_transport::HttpAdmission::new(
            self.connections.clone(),
            self.limits.header_timeout,
            self.limits.write_timeout,
            admit_peer,
        )
    }
}

/// One of the store's secrets, `storage/<store>/<name>`.
pub(crate) fn secret(dir: &std::path::Path, store: &str, name: &str) -> anyhow::Result<String> {
    let tree = dir.join("storage").join(store).join(name);
    let flat = dir.join(format!("storage.{store}.{name}"));
    let path = if tree.exists() { tree } else { flat };
    Ok(std::fs::read_to_string(&path)
        .with_context(|| format!("reading {}", path.display()))?
        .trim_end()
        .to_owned())
}

fn accounted_key(key: &str) -> Option<(uuid::Uuid, ObjectKind)> {
    let mut parts = key.split('/');
    let (Some("o"), Some(org), Some(kind), Some(id), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return None;
    };
    if id.len() != 64
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return None;
    }
    let kind = match kind {
        "packs" => ObjectKind::Pack,
        "snap" => ObjectKind::Snapshot,
        _ => return None,
    };
    Some((org.parse().ok()?, kind))
}

async fn reconcile(db: &Db, upstream: &Upstream, store: &str, quota: u64) -> anyhow::Result<()> {
    let mut lock = db.pool().acquire().await?;
    sqlx::query("select pg_advisory_lock($1)")
        .bind(RECONCILE_LOCK)
        .execute(&mut *lock)
        .await?;
    let result = async {
        object_quota::configure(db, quota).await?;
        let started = object_quota::reconciliation_started(db).await?;
        let objects = AmazonS3Builder::new()
            .with_endpoint(&upstream.endpoint)
            .with_region(GARAGE_REGION)
            .with_bucket_name(anastro_config::garage_bucket(store))
            .with_access_key_id(&upstream.access_key_id)
            .with_secret_access_key(&upstream.secret_access_key)
            .with_virtual_hosted_style_request(false)
            .with_allow_http(upstream.endpoint.starts_with("http://"))
            .build()?;
        let mut listed = objects.list(Some(&ObjectPath::from("o/")));
        let mut adopted = 0u64;
        while let Some(meta) = listed.try_next().await? {
            let key = meta.location.as_ref();
            let Some((org, kind)) = accounted_key(key) else {
                continue;
            };
            object_quota::adopt(db, org, key, kind, meta.size, quota).await?;
            adopted += 1;
        }
        let released = object_quota::release_unseen(db, started).await?;
        tracing::info!(
            adopted,
            released,
            quota,
            "reconciled Garage object quota accounting"
        );
        Ok::<(), anyhow::Error>(())
    }
    .await;
    sqlx::query("select pg_advisory_unlock($1)")
        .bind(RECONCILE_LOCK)
        .execute(&mut *lock)
        .await
        .ok();
    result
}

fn optional_secret(dir: &std::path::Path, store: &str, name: &str) -> Option<String> {
    secret(dir, store, name).ok()
}

pub async fn run(args: Args) -> anyhow::Result<()> {
    let key = GatewayKey::load(&args.secrets, &args.store)?;
    let previous = optional_secret(
        &args.secrets,
        &args.store,
        anastro_config::GARAGE_PREVIOUS_GATEWAY_KEY,
    )
    .zip(optional_secret(
        &args.secrets,
        &args.store,
        anastro_config::GARAGE_PREVIOUS_GATEWAY_UNTIL,
    ))
    .map(|(key, until)| {
        let until = until
            .parse::<i64>()
            .context("previous Garage gateway key deadline")?;
        Ok::<_, anyhow::Error>((
            GatewayKey::new(key.as_bytes()),
            OffsetDateTime::from_unix_timestamp(until)
                .context("previous Garage gateway key deadline")?,
        ))
    })
    .transpose()?;
    let upstream = Upstream {
        endpoint: args.garage.trim_end_matches('/').into(),
        access_key_id: secret(&args.secrets, &args.store, "garage_access_key_id")?,
        secret_access_key: secret(&args.secrets, &args.store, "garage_secret_access_key")?,
        generation: optional_secret(
            &args.secrets,
            &args.store,
            anastro_config::GARAGE_CREDENTIAL_GENERATION,
        )
        .as_deref()
        .unwrap_or("0")
        .parse()
        .context("garage credential generation")?,
    };
    let limits = Limits {
        max_pack_put: args.max_pack_put,
        max_snapshot_put: args.max_snapshot_put,
        max_other_body: args.max_other_body,
        body_budget: args.body_budget,
        connections: args.connections,
        requests: args.requests,
        header_timeout: Duration::from_secs(args.header_timeout_secs),
        body_idle: Duration::from_secs(args.body_idle_secs),
        request_timeout: Duration::from_secs(args.request_timeout_secs),
        upstream_timeout: Duration::from_secs(args.upstream_timeout_secs),
        response_idle: Duration::from_secs(args.response_idle_secs),
        write_timeout: Duration::from_secs(args.write_timeout_secs),
    };
    let admin = Arc::new(admin::Admin::new(&args, &upstream)?);
    tokio::spawn(admin.clone().run());
    let database_password = args
        .database_password_file
        .as_deref()
        .map(std::fs::read_to_string)
        .transpose()
        .context("reading the database password")?;
    let db = loop {
        match anastro_db::connect(
            &args.database_url,
            database_password.as_deref().map(str::trim_end),
        )
        .await
        {
            Ok(db) => match reconcile(&db, &upstream, &args.store, args.org_quota_bytes).await {
                Ok(()) => break db,
                Err(error) => tracing::warn!(
                    error = format!("{error:#}"),
                    "waiting for object quota reconciliation"
                ),
            },
            Err(error) => tracing::warn!(%error, "connecting the object gateway to postgres"),
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    };
    let mut gateway = Gateway::new_accounted(
        &args.store,
        key,
        upstream.clone(),
        db,
        limits,
        args.spool.clone(),
        Duration::from_secs(args.put_once_timeout_secs),
        args.org_quota_bytes,
    )?;
    if let Some((key, until)) = previous {
        gateway = gateway.with_previous_key(key, until);
    }
    let gateway = Arc::new(gateway);
    let admin_router = admin.router(args.layout.storage_nodes.clone());
    let admin_listener = bind_socket(&args.layout.admin_socket)?;
    tokio::spawn(async move {
        anastro_iroh_transport::serve_forwarded(admin_listener, admin_router).await;
    });

    if let Some(addr) = args.listen {
        let listener = tokio::net::TcpListener::bind(addr)
            .await
            .with_context(|| format!("listening on {addr}"))?;
        let router = gateway.clone().router();
        let admission = gateway.admission(|_| true);
        tokio::spawn(anastro_iroh_transport::serve_tcp_admitted(
            listener, router, admission,
        ));
    }
    let nodes = args
        .nodes
        .clone()
        .map(anastro_iroh_transport::Enrolled::watch_file);
    let admission_nodes = nodes.clone();
    let admission = gateway.admission(move |peer| {
        admission_nodes
            .as_ref()
            .is_some_and(|nodes| nodes.contains(&peer.0))
    });
    let router = gateway.router();
    let listener = bind_socket(&args.socket)?;
    tracing::info!(store = %args.store, socket = %args.socket.display(), "serving the garage gateway");
    anastro_iroh_transport::serve_forwarded_admitted_checked(
        listener,
        router,
        admission,
        canonical_http_head,
    )
    .await;
    Ok(())
}

/// The socket, in a directory only `machined` (root) and this service may
/// enter (the unit's `RuntimeDirectory`, 0700): whoever reaches it can claim
/// any peer.
fn bind_socket(path: &std::path::Path) -> anyhow::Result<tokio::net::UnixListener> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(e).with_context(|| format!("removing {}", path.display()));
        }
        _ => {}
    }
    tokio::net::UnixListener::bind(path).with_context(|| format!("binding {}", path.display()))
}

fn prepare_spool(path: &Path) -> anyhow::Result<()> {
    if !path.exists() {
        std::fs::create_dir_all(path)
            .with_context(|| format!("creating spool {}", path.display()))?;
    }
    let metadata = std::fs::symlink_metadata(path)
        .with_context(|| format!("checking spool {}", path.display()))?;
    anyhow::ensure!(
        metadata.is_dir() && !metadata.file_type().is_symlink(),
        "spool {} is not a real directory",
        path.display()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        if !entry.file_name().to_string_lossy().starts_with("upload-") {
            continue;
        }
        let metadata = std::fs::symlink_metadata(entry.path())?;
        if metadata.is_file() || metadata.file_type().is_symlink() {
            std::fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

async fn handle(State(gw): State<Arc<Gateway>>, req: Request) -> Response {
    let permit = match gw.requests.clone().try_acquire_owned() {
        Ok(permit) => permit,
        Err(_) => {
            return S3Error(
                StatusCode::SERVICE_UNAVAILABLE,
                "SlowDown",
                "the gateway request budget is full".into(),
            )
            .into_response();
        }
    };
    let deadline = Instant::now() + gw.limits.request_timeout;
    let response = match tokio::time::timeout_at(deadline, serve(&gw, req)).await {
        Ok(Ok(response)) => response,
        Ok(Err(error)) => error.into_response(),
        Err(_) => S3Error(
            StatusCode::REQUEST_TIMEOUT,
            "RequestTimeout",
            "the request exceeded its total deadline".into(),
        )
        .into_response(),
    };
    hold_request(response, permit, deadline)
}

/// An S3 error response.
#[derive(Debug)]
struct S3Error(StatusCode, &'static str, String);

impl IntoResponse for S3Error {
    fn into_response(self) -> Response {
        let S3Error(status, code, message) = self;
        let body = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Error><Code>{code}</Code><Message>{}</Message></Error>",
            message
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
        );
        (status, [("content-type", "application/xml")], body).into_response()
    }
}

fn refused(r: Refused) -> S3Error {
    let code = match r {
        Refused::Unsigned => "AccessDenied",
        Refused::Malformed(_) | Refused::NonCanonical(_) => "AuthorizationHeaderMalformed",
        Refused::Streaming => "NotImplemented",
        Refused::Skewed => "RequestTimeTooSkewed",
        Refused::Expired => "AccessDenied",
        Refused::Mismatch => "SignatureDoesNotMatch",
    };
    let status = match r {
        Refused::Streaming => StatusCode::NOT_IMPLEMENTED,
        Refused::Malformed(_) | Refused::NonCanonical(_) => StatusCode::BAD_REQUEST,
        _ => StatusCode::FORBIDDEN,
    };
    S3Error(status, code, r.to_string())
}

fn bad_gateway(e: impl std::fmt::Display) -> S3Error {
    S3Error(
        StatusCode::BAD_GATEWAY,
        "InternalError",
        format!("reaching Garage: {e}"),
    )
}

fn quota_error(error: object_quota::Error) -> S3Error {
    match error {
        object_quota::Error::QuotaExceeded => S3Error(
            StatusCode::INSUFFICIENT_STORAGE,
            "QuotaExceeded",
            error.to_string(),
        ),
        object_quota::Error::Busy => {
            S3Error(StatusCode::CONFLICT, "OperationAborted", error.to_string())
        }
        object_quota::Error::Invalid(_) => {
            S3Error(StatusCode::BAD_REQUEST, "InvalidRequest", error.to_string())
        }
        object_quota::Error::Stale | object_quota::Error::Database(_) => S3Error(
            StatusCode::SERVICE_UNAVAILABLE,
            "ServiceUnavailable",
            "object quota accounting is temporarily unavailable".into(),
        ),
    }
}

fn request_object_key(bucket: &str, path: &str) -> Option<String> {
    let rest = path.strip_prefix('/')?;
    let (encoded_bucket, key) = rest.split_once('/')?;
    let encoded_bucket = sigv4::decode_canonical(encoded_bucket).ok()?;
    let key = sigv4::decode_canonical(key).ok()?;
    (encoded_bucket == bucket).then_some(key)
}

/// Headers passed on to Garage as they came, besides the `x-amz-` ones the
/// gateway signs again.
const PASSED: &[&str] = &[
    "range",
    "content-type",
    "content-length",
    "content-md5",
    "content-encoding",
    "content-disposition",
    "content-language",
    "cache-control",
    "expires",
    "if-match",
    "if-none-match",
    "if-modified-since",
    "if-unmodified-since",
];

/// `x-amz-` headers the gateway sets itself on the way to Garage.
const RESIGNED: &[&str] = &["x-amz-date", "x-amz-content-sha256", "x-amz-security-token"];
const MAX_DELETE_OBJECTS_XML: usize = 2 << 20;

#[derive(Deserialize)]
struct DeleteResult {
    #[serde(rename = "Deleted", default)]
    deleted: Vec<DeletedObject>,
}

#[derive(Deserialize)]
struct DeletedObject {
    #[serde(rename = "Key")]
    key: String,
}

#[allow(clippy::too_many_arguments)]
async fn forward_bulk_delete(
    gw: &Gateway,
    path: &str,
    query: &str,
    headers: &[(String, String)],
    payload: &str,
    body: reqwest::Body,
) -> Result<Response, S3Error> {
    let response = forward(gw, "POST", path, query, headers, payload, body, None).await?;
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, MAX_DELETE_OBJECTS_XML)
        .await
        .map_err(bad_gateway)?;
    if parts.status.is_success()
        && let Some(accounting) = &gw.accounting
    {
        let result: DeleteResult = quick_xml::de::from_reader(bytes.as_ref())
            .map_err(|error| bad_gateway(format!("invalid DeleteObjects response: {error}")))?;
        for deleted in result.deleted {
            if let Some((org, _)) = accounted_key(&deleted.key) {
                object_quota::release_object(&accounting.db, org, &deleted.key)
                    .await
                    .map_err(quota_error)?;
            }
        }
    }
    Ok(Response::from_parts(parts, Body::from(bytes)))
}

async fn serve(gw: &Gateway, req: Request) -> Result<Response, S3Error> {
    let (parts, body) = req.into_parts();
    validate_request_target(&parts.uri)?;
    let headers: Vec<(String, String)> = parts
        .headers
        .iter()
        .map(|(k, v)| {
            v.to_str()
                .map(|v| (k.as_str().to_owned(), v.to_owned()))
                .map_err(|_| refused(Refused::NonCanonical("header bytes")))
        })
        .collect::<Result<_, _>>()?;
    let method = parts.method.as_str();
    let path = parts.uri.path();
    let query = parts.uri.query().unwrap_or("");
    let canonical = sigv4::canonicalize(Incoming {
        method,
        path,
        query,
        headers: &headers,
    })
    .map_err(refused)?;
    let signer = sigv4::parse(&canonical).map_err(refused)?;
    if signer.service != "s3" || signer.region != GARAGE_REGION {
        return Err(S3Error(
            StatusCode::BAD_REQUEST,
            "AuthorizationHeaderMalformed",
            format!("sign for region {GARAGE_REGION:?} and service \"s3\""),
        ));
    }
    let now = OffsetDateTime::now_utc();
    let Some((grant, secret)) = gw.key.grant(&gw.store, &signer.access_key_id, now) else {
        return Err(S3Error(
            StatusCode::FORBIDDEN,
            "InvalidAccessKeyId",
            "unknown or expired access key".into(),
        ));
    };
    if let Err(current) = sigv4::verify(&canonical, &signer, &secret, now) {
        let accepted_previous = gw
            .previous_key
            .as_ref()
            .filter(|(_, until)| now < *until)
            .and_then(|(key, _)| key.grant(&gw.store, &signer.access_key_id, now))
            .is_some_and(|(_, secret)| sigv4::verify(&canonical, &signer, &secret, now).is_ok());
        if !accepted_previous {
            return Err(refused(current));
        }
    }
    let forwarded_headers: Vec<(String, String)> = canonical
        .headers()
        .iter()
        .filter(|(name, _)| {
            let forwarded = PASSED.contains(&name.as_str())
                || (name.starts_with("x-amz-") && !RESIGNED.contains(&name.as_str()));
            !forwarded || signer.signs(name)
        })
        .cloned()
        .collect();
    let access = garage::authorize_canonical(
        grant,
        signer.presigned,
        &gw.bucket,
        canonical.method(),
        canonical.bucket(),
        canonical.key(),
        canonical.query_pairs(),
    )
    .map_err(|why| S3Error(StatusCode::FORBIDDEN, "AccessDenied", why.into()))?;
    match access {
        Access::Forward { list_prefix } => {
            let limit = body_limit(gw, path);
            let length = content_length(&parts.headers, false, limit)?;
            let permit = reserve_body(gw, length)?;
            let payload = forwarded_headers
                .iter()
                .find(|(k, _)| k == "x-amz-content-sha256")
                .map(|(_, v)| v.clone())
                .unwrap_or_else(|| "UNSIGNED-PAYLOAD".into());
            let object = (canonical.method() == "DELETE")
                .then(|| request_object_key(&gw.bucket, canonical.path()))
                .flatten()
                .and_then(|key| accounted_key(&key).map(|(org, _)| (org, key)));
            let body = reqwest::Body::wrap_stream(admitted_body(
                body,
                length,
                permit,
                gw.limits.body_idle,
            ));
            let response = if canonical.method() == "POST"
                && canonical
                    .query_pairs()
                    .iter()
                    .any(|(name, value)| name == "delete" && value.is_empty())
            {
                forward_bulk_delete(
                    gw,
                    canonical.path(),
                    canonical.query(),
                    &forwarded_headers,
                    &payload,
                    body,
                )
                .await?
            } else {
                forward(
                    gw,
                    canonical.method(),
                    canonical.path(),
                    canonical.query(),
                    &forwarded_headers,
                    &payload,
                    body,
                    list_prefix.as_deref(),
                )
                .await?
            };
            if response.status().is_success()
                && let (Some(accounting), Some((org, key))) = (&gw.accounting, object)
            {
                object_quota::release_object(&accounting.db, org, &key)
                    .await
                    .map_err(quota_error)?;
            }
            Ok(response)
        }
        Access::PutOnce { key, object } => {
            let limit = match object {
                PutObject::Pack(_) => gw.limits.max_pack_put,
                PutObject::Snapshot(_) => gw.limits.max_snapshot_put,
            };
            let length = content_length(&parts.headers, true, limit)?;
            let (org, kind) = accounted_key(&key).ok_or_else(|| {
                S3Error(
                    StatusCode::BAD_REQUEST,
                    "InvalidRequest",
                    "the object key is not quota-accountable".into(),
                )
            })?;
            let reservation = if let Some(accounting) = &gw.accounting {
                match object_quota::reserve(
                    &accounting.db,
                    org,
                    &key,
                    kind,
                    u64::from(length),
                    accounting.quota,
                    accounting.lease,
                )
                .await
                .map_err(quota_error)?
                {
                    Reserved::New(reservation) => Some(reservation),
                    Reserved::AlreadyCommitted => None,
                }
            } else {
                None
            };
            let upload = put_once(
                gw,
                canonical.path(),
                &key,
                object,
                &forwarded_headers,
                body,
                length,
                reservation.as_ref(),
            );
            tokio::pin!(upload);
            let result = loop {
                let Some(accounting) = &gw.accounting else {
                    break upload.await;
                };
                let Some(reservation) = reservation.as_ref() else {
                    break upload.await;
                };
                tokio::select! {
                    result = &mut upload => break result,
                    () = tokio::time::sleep(accounting.lease / 3) => {
                        object_quota::renew(&accounting.db, reservation, accounting.lease)
                            .await
                            .map_err(quota_error)?;
                    }
                }
            };
            if (result.is_err()
                || result
                    .as_ref()
                    .is_ok_and(|response| !response.status().is_success()))
                && let (Some(accounting), Some(reservation)) =
                    (&gw.accounting, reservation.as_ref())
            {
                object_quota::release_reservation(&accounting.db, reservation)
                    .await
                    .map_err(quota_error)?;
            }
            result
        }
    }
}

fn body_limit(gw: &Gateway, path: &str) -> u32 {
    if path.contains("/packs/") {
        gw.limits.max_pack_put
    } else if path.contains("/snap/") {
        gw.limits.max_snapshot_put
    } else {
        gw.limits.max_other_body
    }
}

fn content_length(headers: &HeaderMap, required: bool, limit: u32) -> Result<u32, S3Error> {
    if headers.contains_key("transfer-encoding") {
        return Err(S3Error(
            StatusCode::LENGTH_REQUIRED,
            "MissingContentLength",
            "chunked request bodies are not admitted".into(),
        ));
    }
    let length = match headers.get("content-length") {
        Some(value) => value
            .to_str()
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .ok_or_else(|| {
                S3Error(
                    StatusCode::BAD_REQUEST,
                    "InvalidArgument",
                    "invalid Content-Length".into(),
                )
            })?,
        None if required => {
            return Err(S3Error(
                StatusCode::LENGTH_REQUIRED,
                "MissingContentLength",
                "a PUT requires Content-Length".into(),
            ));
        }
        None => 0,
    };
    if length > u64::from(limit) {
        return Err(S3Error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "EntityTooLarge",
            format!("this object format stores at most {limit} bytes"),
        ));
    }
    Ok(length as u32)
}

fn reserve_body(gw: &Gateway, length: u32) -> Result<Option<OwnedSemaphorePermit>, S3Error> {
    if length == 0 {
        return Ok(None);
    }
    gw.bodies
        .clone()
        .try_acquire_many_owned(length)
        .map(Some)
        .map_err(|_| {
            S3Error(
                StatusCode::SERVICE_UNAVAILABLE,
                "SlowDown",
                "the gateway body-byte budget is full".into(),
            )
        })
}

struct IncomingBody {
    stream: Pin<Box<dyn Stream<Item = Result<Bytes, axum::Error>> + Send>>,
    remaining: u64,
    _permit: Option<OwnedSemaphorePermit>,
    idle: Duration,
}

fn admitted_body(
    body: Body,
    length: u32,
    permit: Option<OwnedSemaphorePermit>,
    idle: Duration,
) -> impl Stream<Item = Result<Bytes, io::Error>> + Send + 'static {
    futures::stream::unfold(
        IncomingBody {
            stream: Box::pin(body.into_data_stream()),
            remaining: u64::from(length),
            _permit: permit,
            idle,
        },
        |mut state| async move {
            let next = tokio::time::timeout(state.idle, state.stream.next()).await;
            let item = match next {
                Err(_) => Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "request body idle timeout",
                )),
                Ok(Some(Ok(bytes))) if bytes.len() as u64 <= state.remaining => {
                    state.remaining -= bytes.len() as u64;
                    Ok(bytes)
                }
                Ok(Some(Ok(_))) => Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "request body exceeds Content-Length",
                )),
                Ok(Some(Err(error))) => Err(io::Error::other(error)),
                Ok(None) if state.remaining == 0 => return None,
                Ok(None) => Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "request body shorter than Content-Length",
                )),
            };
            Some((item, state))
        },
    )
}

fn validate_request_target(uri: &Uri) -> Result<(), S3Error> {
    let raw = uri.to_string();
    if uri.scheme().is_some() || uri.authority().is_some() {
        return Err(refused(Refused::NonCanonical("absolute-form target")));
    }
    if !uri.path().starts_with('/')
        || uri.path().starts_with("//")
        || uri.path().contains('#')
        || uri.query().is_some_and(str::is_empty)
        || uri.query().is_some_and(|q| q.contains('#'))
        || raw.contains('#')
    {
        return Err(refused(Refused::NonCanonical("request target")));
    }
    Ok(())
}

fn canonical_http_head(head: &[u8]) -> bool {
    let Some(lines) = head.strip_suffix(b"\r\n\r\n") else {
        return false;
    };
    let mut lines = lines.split(|byte| *byte == b'\n');
    let Some(request) = lines.next().and_then(|line| line.strip_suffix(b"\r")) else {
        return false;
    };
    let parts: Vec<&[u8]> = request.split(|byte| *byte == b' ').collect();
    let [method, target, version] = parts.as_slice() else {
        return false;
    };
    if method.is_empty()
        || !method.iter().all(u8::is_ascii_uppercase)
        || !target.starts_with(b"/")
        || target.starts_with(b"//")
        || target.ends_with(b"?")
        || target.contains(&b'#')
        || !matches!(*version, b"HTTP/1.0" | b"HTTP/1.1")
    {
        return false;
    }
    let mut names = std::collections::HashSet::new();
    for line in lines {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let Some(colon) = line.iter().position(|byte| *byte == b':') else {
            return false;
        };
        let name = &line[..colon];
        if name.is_empty()
            || !name
                .iter()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
            || !names.insert(name)
        {
            return false;
        }
        let value = &line[colon + 1..];
        let Some(value) = value.strip_prefix(b" ") else {
            return false;
        };
        if value.is_empty()
            || value.first() == Some(&b' ')
            || value.last() == Some(&b' ')
            || value.windows(2).any(|pair| pair == b"  ")
            || value
                .iter()
                .any(|byte| byte.is_ascii_control() || *byte == 0x7f)
        {
            return false;
        }
    }
    true
}

/// `req` to Garage with Garage's signature, and its answer as it comes.
#[allow(clippy::too_many_arguments)]
async fn forward(
    gw: &Gateway,
    method: &str,
    path: &str,
    query: &str,
    headers: &[(String, String)],
    payload: &str,
    body: reqwest::Body,
    list_prefix: Option<&str>,
) -> Result<Response, S3Error> {
    let up = &gw.upstream;
    let amz: Vec<(&str, &str)> = headers
        .iter()
        .filter(|(k, _)| k.starts_with("x-amz-") && !RESIGNED.contains(&k.as_str()))
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let signed = sigv4::sign_headers_with_payload(
        &sigv4::Credentials {
            access_key_id: &up.access_key_id,
            secret_access_key: &up.secret_access_key,
            session_token: None,
        },
        &sigv4::Scope {
            region: GARAGE_REGION,
            service: "s3",
        },
        method,
        up.host(),
        path,
        query,
        &amz,
        payload,
        OffsetDateTime::now_utc(),
    );
    let url = if query.is_empty() {
        format!("{}{path}", up.endpoint)
    } else {
        format!("{}{path}?{query}", up.endpoint)
    };
    let method = reqwest::Method::from_bytes(method.as_bytes()).map_err(|_| {
        S3Error(
            StatusCode::METHOD_NOT_ALLOWED,
            "MethodNotAllowed",
            method.into(),
        )
    })?;
    let is_head = method == reqwest::Method::HEAD;
    let mut out = gw.http.request(method, url).body(body);
    for (k, v) in headers {
        if PASSED.contains(&k.as_str()) {
            out = out.header(k, v);
        }
    }
    for (k, v) in amz {
        out = out.header(k, v);
    }
    for (k, v) in &signed {
        out = out.header(k, v);
    }
    let resp = tokio::time::timeout(gw.limits.upstream_timeout, out.send())
        .await
        .map_err(|_| bad_gateway("upstream response header timeout"))?
        .map_err(|error| {
            tracing::warn!(%error, "Garage rejected an HTTP response");
            bad_gateway("upstream request failed")
        })?;
    let mut answer = Response::builder().status(resp.status().as_u16());
    let (headers, body_length) =
        response_headers(resp.status(), is_head, resp.headers()).map_err(bad_gateway)?;
    *answer.headers_mut().expect("a fresh builder") = headers;
    if let Some(prefix) = list_prefix
        && resp.status().is_success()
    {
        let body = collect_list_body(resp, gw.limits.response_idle).await?;
        validate_list_response(&body, prefix)?;
        return answer.body(Body::from(body)).map_err(bad_gateway);
    }
    let idle = gw.limits.response_idle;
    let stream = futures::stream::unfold(
        (Box::pin(resp.bytes_stream()), idle),
        |(mut stream, idle)| async move {
            let item = match tokio::time::timeout(idle, stream.next()).await {
                Ok(Some(Ok(bytes))) => Ok(bytes),
                Ok(Some(Err(error))) => Err(io::Error::other(error)),
                Ok(None) => return None,
                Err(_) => Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "upstream response idle timeout",
                )),
            };
            Some((item, (stream, idle)))
        },
    );
    let body = Body::from_stream(stream);
    let body = match body_length {
        Some(length) => Body::new(KnownLengthBody::new(body, length)),
        None => body,
    };
    answer.body(body).map_err(bad_gateway)
}

/// A streamed body whose validated upstream length becomes an exact size hint.
/// Hyper uses the hint to choose downstream framing without receiving Garage's
/// Content-Length header.
struct KnownLengthBody {
    inner: Body,
    remaining: u64,
}

impl KnownLengthBody {
    fn new(inner: Body, length: u64) -> Self {
        Self {
            inner,
            remaining: length,
        }
    }
}

impl http_body::Body for KnownLengthBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        match Pin::new(&mut self.inner).poll_frame(cx) {
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    let Ok(length) = u64::try_from(data.len()) else {
                        return Poll::Ready(Some(Err(axum::Error::new(std::io::Error::other(
                            "Garage response body is too large",
                        )))));
                    };
                    let Some(remaining) = self.remaining.checked_sub(length) else {
                        return Poll::Ready(Some(Err(axum::Error::new(std::io::Error::other(
                            "Garage response exceeded Content-Length",
                        )))));
                    };
                    self.remaining = remaining;
                }
                Poll::Ready(Some(Ok(frame)))
            }
            Poll::Ready(None) if self.remaining != 0 => {
                Poll::Ready(Some(Err(axum::Error::new(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "Garage response ended before Content-Length",
                )))))
            }
            other => other,
        }
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.remaining)
    }
}

/// Validate Garage's response metadata and return only end-to-end headers plus
/// an exact body length hint. A HEAD response keeps one canonical
/// Content-Length because there is no body to frame.
fn response_headers(
    status: StatusCode,
    is_head: bool,
    from: &reqwest::header::HeaderMap,
) -> Result<(HeaderMap, Option<u64>), &'static str> {
    if status.as_u16() / 100 == 3 && status != StatusCode::NOT_MODIFIED {
        return Err("Garage returned a redirect");
    }
    if status == StatusCode::SWITCHING_PROTOCOLS || from.contains_key(UPGRADE) {
        return Err("Garage returned an unsolicited protocol upgrade");
    }
    if from.contains_key(TRAILER) {
        return Err("Garage returned forbidden trailers");
    }

    let mut count = 0usize;
    let mut bytes = 0usize;
    for (name, value) in from {
        count = count
            .checked_add(1)
            .ok_or("too many Garage response headers")?;
        bytes = bytes
            .checked_add(name.as_str().len() + value.as_bytes().len() + 4)
            .ok_or("Garage response headers are too large")?;
        if count > MAX_UPSTREAM_RESPONSE_HEADERS {
            return Err("too many Garage response headers");
        }
        if bytes > MAX_UPSTREAM_RESPONSE_HEADER_BYTES {
            return Err("Garage response headers are too large");
        }
        if value
            .as_bytes()
            .iter()
            .any(|b| *b != b'\t' && !(0x20..=0x7e).contains(b))
        {
            return Err("Garage returned invalid header bytes");
        }
    }

    let mut nominated = HashSet::new();
    for value in from.get_all("connection") {
        let value = value
            .to_str()
            .map_err(|_| "Garage returned malformed Connection tokens")?;
        for token in value.split(',') {
            let token = token.trim_matches([' ', '\t']);
            if token.is_empty() {
                return Err("Garage returned malformed Connection tokens");
            }
            let name = HeaderName::from_bytes(token.as_bytes())
                .map_err(|_| "Garage returned malformed Connection tokens")?;
            nominated.insert(name);
        }
    }

    let content_length = canonical_content_length(from)?;
    if content_length.is_some() && from.contains_key(TRANSFER_ENCODING) {
        return Err("Garage returned conflicting response framing");
    }
    validate_transfer_encoding(from)?;
    if (status.is_informational() || status == StatusCode::NO_CONTENT) && content_length.is_some() {
        return Err("Garage returned Content-Length for a bodyless response");
    }

    const HOP_BY_HOP: &[&str] = &[
        "connection",
        "keep-alive",
        "proxy-authenticate",
        "proxy-authorization",
        "proxy-connection",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
    ];
    let mut to = HeaderMap::new();
    for (name, value) in from {
        if HOP_BY_HOP.contains(&name.as_str())
            || nominated.contains(name)
            || name == CONTENT_LENGTH
            || name == LOCATION
        {
            continue;
        }
        to.append(name.clone(), value.clone());
    }
    let content_length = (!nominated.contains(&CONTENT_LENGTH))
        .then_some(content_length)
        .flatten();
    let body_length = if is_head || status == StatusCode::NOT_MODIFIED {
        None
    } else {
        content_length
    };
    if body_length.is_none()
        && let Some(length) = content_length
    {
        to.insert(
            CONTENT_LENGTH,
            HeaderValue::from_str(&length.to_string()).expect("u64 is a header value"),
        );
    }
    Ok((to, body_length))
}

fn canonical_content_length(
    headers: &reqwest::header::HeaderMap,
) -> Result<Option<u64>, &'static str> {
    let mut length = None;
    for value in headers.get_all(CONTENT_LENGTH) {
        let value = value
            .to_str()
            .map_err(|_| "Garage returned an invalid Content-Length")?;
        for item in value.split(',') {
            let item = item.trim_matches([' ', '\t']);
            if item.is_empty() || !item.bytes().all(|b| b.is_ascii_digit()) {
                return Err("Garage returned an invalid Content-Length");
            }
            let parsed = item
                .parse::<u64>()
                .map_err(|_| "Garage returned an invalid Content-Length")?;
            if length.is_some_and(|old| old != parsed) {
                return Err("Garage returned ambiguous Content-Length values");
            }
            length = Some(parsed);
        }
    }
    Ok(length)
}

fn validate_transfer_encoding(headers: &reqwest::header::HeaderMap) -> Result<(), &'static str> {
    let values: Vec<_> = headers.get_all(TRANSFER_ENCODING).iter().collect();
    if values.is_empty() {
        return Ok(());
    }
    if values.len() != 1 {
        return Err("Garage returned unsafe Transfer-Encoding");
    }
    let value = values[0]
        .to_str()
        .map_err(|_| "Garage returned unsafe Transfer-Encoding")?;
    if !value
        .trim_matches([' ', '\t'])
        .eq_ignore_ascii_case("chunked")
    {
        return Err("Garage returned unsafe Transfer-Encoding");
    }
    Ok(())
}

const MAX_LIST_RESPONSE: usize = 16 << 20;

async fn collect_list_body(resp: reqwest::Response, idle: Duration) -> Result<Bytes, S3Error> {
    let mut stream = resp.bytes_stream();
    let mut body = Vec::new();
    loop {
        let chunk = tokio::time::timeout(idle, stream.try_next())
            .await
            .map_err(|_| bad_gateway("upstream list response idle timeout"))?
            .map_err(bad_gateway)?;
        let Some(chunk) = chunk else {
            break;
        };
        if body.len().saturating_add(chunk.len()) > MAX_LIST_RESPONSE {
            return Err(bad_gateway("ListObjectsV2 response exceeds 16 MiB"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body.into())
}

fn validate_list_response(body: &[u8], scope: &str) -> Result<(), S3Error> {
    let xml = std::str::from_utf8(body).map_err(|_| bad_gateway("non-UTF-8 list response"))?;
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut root = false;
    let mut encoding = None;
    let mut names = Vec::new();
    let mut truncated = None;
    let mut next = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(tag)) => {
                let name = tag.name();
                if !root {
                    if name != QName("ListBucketResult") {
                        return Err(bad_gateway("list response has the wrong root element"));
                    }
                    root = true;
                    continue;
                }
                if matches!(
                    name.as_ref(),
                    "EncodingType" | "Key" | "Prefix" | "NextContinuationToken" | "IsTruncated"
                ) {
                    let value = reader
                        .read_text(name)
                        .map_err(|e| bad_gateway(format!("malformed list response: {e}")))?
                        .xml_content(XmlVersion::Implicit1_0)
                        .into_owned();
                    let value = quick_xml::escape::unescape(&value)
                        .map_err(|e| bad_gateway(format!("malformed list response text: {e}")))?
                        .into_owned();
                    match name.as_ref() {
                        "EncodingType" => set_xml_once(&mut encoding, value, "EncodingType")?,
                        "Key" => names.push((false, value)),
                        "Prefix" => names.push((true, value)),
                        "NextContinuationToken" => {
                            set_xml_once(&mut next, value, "NextContinuationToken")?;
                        }
                        "IsTruncated" => set_xml_once(&mut truncated, value, "IsTruncated")?,
                        _ => {}
                    }
                }
            }
            Ok(Event::DocType(_)) => {
                return Err(bad_gateway("DOCTYPE in list response"));
            }
            Ok(Event::Empty(tag))
                if matches!(
                    tag.name().as_ref(),
                    "ListBucketResult"
                        | "EncodingType"
                        | "Key"
                        | "Prefix"
                        | "NextContinuationToken"
                        | "IsTruncated"
                ) =>
            {
                return Err(bad_gateway("empty security field in list response"));
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(bad_gateway(format!("malformed list response: {e}"))),
            _ => {}
        }
    }
    if !root {
        return Err(bad_gateway("empty list response"));
    }
    let encoded = match encoding.as_deref() {
        None => false,
        Some("url") => true,
        Some(_) => return Err(bad_gateway("unknown list response encoding")),
    };
    for (is_prefix, name) in names {
        let name = if encoded {
            sigv4::decode_canonical(&name)
                .map_err(|e| bad_gateway(format!("non-canonical listed key: {e}")))?
        } else {
            name
        };
        sigv4::validate_key_path(&name, is_prefix)
            .map_err(|e| bad_gateway(format!("non-canonical listed key: {e}")))?;
        if !name.starts_with(scope) {
            return Err(bad_gateway(
                "Garage returned a key outside the reader's org",
            ));
        }
    }
    match truncated.as_deref() {
        Some("true") => {
            let token = next
                .as_deref()
                .ok_or_else(|| bad_gateway("truncated list response has no valid token"))?;
            sigv4::validate_continuation_token(token)
                .map_err(|e| bad_gateway(format!("non-canonical list continuation token: {e}")))?;
        }
        Some("false") if next.is_some() => {
            return Err(bad_gateway(
                "untruncated list response has a continuation token",
            ));
        }
        Some("false") => {}
        _ => return Err(bad_gateway("invalid IsTruncated in list response")),
    }
    Ok(())
}

fn set_xml_once(
    slot: &mut Option<String>,
    value: String,
    field: &'static str,
) -> Result<(), S3Error> {
    if slot.replace(value).is_some() {
        return Err(bad_gateway(format!("duplicate {field} in list response")));
    }
    Ok(())
}

/// Store `key` only once across every gateway, and a pack only if `body` is
/// what its ID says (§12.5). Garage has no conditional PutObject, so a
/// committed database row reserves the first digest and a row lock serializes
/// inspection and upload. If the process dies in between, an identical retry
/// hashes any object Garage accepted and finishes the commit.
async fn put_once(
    gw: &Gateway,
    path: &str,
    key: &str,
    object: PutObject,
    headers: &[(String, String)],
    body: Body,
    length: u32,
    reservation: Option<&Reservation>,
) -> Result<Response, S3Error> {
    let permit = reserve_body(gw, length)?;
    let mut spool = spool_body(gw, body, length, permit).await?;
    match object {
        PutObject::Pack(id) if spool.blake3.as_bytes() != &id => {
            return Err(S3Error(
                StatusCode::BAD_REQUEST,
                "BadDigest",
                "the body isn't the pack its key names".into(),
            ));
        }
        PutObject::Snapshot(id) => {
            let bytes = spool.read_all().await.map_err(bad_gateway)?;
            let parsed =
                anastro_dwfs_engine::snapshot::SnapshotObject::parse(&bytes).map_err(|e| {
                    S3Error(
                        StatusCode::BAD_REQUEST,
                        "BadDigest",
                        format!("invalid snapshot object: {e}"),
                    )
                })?;
            if parsed.id().0 != id {
                return Err(S3Error(
                    StatusCode::BAD_REQUEST,
                    "BadDigest",
                    "the body isn't the snapshot its key names".into(),
                ));
            }
        }
        PutObject::Pack(_) => {}
    }
    let digest = *spool.blake3.as_bytes();
    let size = i64::from(spool.len);
    let mut conn = gw
        .db
        .write()
        .await
        .map_err(|e| put_once_db("acquiring a connection", e))?;
    // INSERT is the atomic race point. Commit this reservation before Garage
    // sees a byte: a connection failure after PutObject can be ambiguous, and
    // must never free the key for a different digest.
    let inserted = sqlx::query(
        "insert into objects.garage_put_once (store, object_key, digest, size, committed_at) \
         values ($1, $2, $3, $4, null) on conflict do nothing",
    )
    .bind(&gw.store)
    .bind(key)
    .bind(digest.as_slice())
    .bind(size)
    .execute(&mut *conn)
    .await
    .map_err(|e| put_once_db("reserving the key", e))?
    .rows_affected()
        == 1;
    let mut tx = conn
        .begin()
        .await
        .map_err(|e| put_once_db("beginning the object commit", e))?;
    // If a gateway freezes without dropping its connection, Postgres releases
    // the row lock after both bounded Garage calls plus a grace period. The
    // upload future times out first, so another process never runs beside it.
    let stale_after_ms = gw
        .put_once_timeout
        .as_millis()
        .saturating_mul(2)
        .saturating_add(30_000);
    sqlx::query("select set_config('idle_in_transaction_session_timeout', $1, true)")
        .bind(format!("{stale_after_ms}ms"))
        .execute(&mut *tx)
        .await
        .map_err(|e| put_once_db("bounding the reservation", e))?;
    let row = sqlx::query(
        "select digest, size from objects.garage_put_once \
         where store=$1 and object_key=$2 for update",
    )
    .bind(&gw.store)
    .bind(key)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| put_once_db("locking the key", e))?;
    let recorded: Vec<u8> = row.get("digest");
    let recorded_size: i64 = row.get("size");
    if !inserted && (recorded.as_slice() != digest || recorded_size != size) {
        return Err(conflicting_put());
    }

    let stored = tokio::time::timeout(gw.put_once_timeout, inspect_object(gw, path))
        .await
        .map_err(|_| bad_gateway("the Garage integrity check timed out"))??;
    if let Some((stored_digest, stored_size)) = stored {
        if inserted {
            sqlx::query(
                "update objects.garage_put_once set digest=$3, size=$4, committed_at=now() \
                 where store=$1 and object_key=$2",
            )
            .bind(&gw.store)
            .bind(key)
            .bind(stored_digest.as_slice())
            .bind(stored_size)
            .execute(&mut *tx)
            .await
            .map_err(|e| put_once_db("recovering an uploaded object", e))?;
        } else if recorded.as_slice() != stored_digest || recorded_size != stored_size {
            return Err(S3Error(
                StatusCode::BAD_GATEWAY,
                "InternalError",
                "Garage's bytes differ from the committed put-once digest".into(),
            ));
        }
        if !inserted {
            sqlx::query(
                "update objects.garage_put_once set committed_at=coalesce(committed_at, now()) \
                 where store=$1 and object_key=$2",
            )
            .bind(&gw.store)
            .bind(key)
            .execute(&mut *tx)
            .await
            .map_err(|e| put_once_db("committing recovered bytes", e))?;
        }
        if let Some(reservation) = reservation {
            object_quota::commit_in(&mut tx, reservation)
                .await
                .map_err(quota_error)?;
        }
        tx.commit()
            .await
            .map_err(|e| put_once_db("committing recovered bytes", e))?;
        if stored_digest == digest && stored_size == size {
            return Ok(StatusCode::OK.into_response());
        }
        return Err(conflicting_put());
    }

    let sha256 = spool.sha256.clone();
    let passed: Vec<(String, String)> = headers
        .iter()
        .filter(|(k, _)| k == "content-type" || k == "content-md5")
        .cloned()
        .chain([("content-length".to_owned(), spool.len.to_string())])
        .collect();
    let response = tokio::time::timeout(
        gw.put_once_timeout,
        forward(
            gw,
            "PUT",
            path,
            "",
            &passed,
            &sha256,
            spool.into_body(),
            None,
        ),
    )
    .await
    .map_err(|_| bad_gateway("the Garage PutObject timed out"))??;
    if !response.status().is_success() {
        return Ok(response);
    }
    sqlx::query(
        "update objects.garage_put_once set committed_at=coalesce(committed_at, now()) \
         where store=$1 and object_key=$2",
    )
    .bind(&gw.store)
    .bind(key)
    .execute(&mut *tx)
    .await
    .map_err(|e| put_once_db("recording the stored object", e))?;
    if let Some(reservation) = reservation {
        object_quota::commit_in(&mut tx, reservation)
            .await
            .map_err(quota_error)?;
    }
    tx.commit()
        .await
        .map_err(|e| put_once_db("committing the stored object", e))?;
    Ok(response)
}

async fn inspect_object(gw: &Gateway, path: &str) -> Result<Option<([u8; 32], i64)>, S3Error> {
    let response = forward(
        gw,
        "GET",
        path,
        "",
        &[],
        sigv4::EMPTY_SHA256,
        reqwest::Body::from(Bytes::new()),
        None,
    )
    .await?;
    if response.status() == StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !response.status().is_success() {
        return Err(bad_gateway(format!(
            "the Garage integrity check answered {}",
            response.status()
        )));
    }
    let mut body = response.into_body().into_data_stream();
    let mut hasher = blake3::Hasher::new();
    let mut size = 0i64;
    while let Some(chunk) = body.try_next().await.map_err(bad_gateway)? {
        size = size
            .checked_add(i64::try_from(chunk.len()).expect("a chunk fits in i64"))
            .ok_or_else(|| bad_gateway("Garage returned an object larger than i64"))?;
        hasher.update(&chunk);
    }
    Ok(Some((*hasher.finalize().as_bytes(), size)))
}

fn conflicting_put() -> S3Error {
    S3Error(
        StatusCode::PRECONDITION_FAILED,
        "PreconditionFailed",
        "different bytes are already stored for this object key".into(),
    )
}

fn put_once_db(action: &str, error: sqlx::Error) -> S3Error {
    S3Error(
        StatusCode::BAD_GATEWAY,
        "InternalError",
        format!("{action} in the put-once database: {error}"),
    )
}

struct Spool {
    file: tokio::fs::File,
    _path: TempPath,
    _permit: Option<OwnedSemaphorePermit>,
    len: u32,
    blake3: blake3::Hash,
    sha256: String,
}

impl Spool {
    async fn read_all(&mut self) -> io::Result<Vec<u8>> {
        self.file.seek(std::io::SeekFrom::Start(0)).await?;
        let mut bytes = Vec::with_capacity(self.len as usize);
        self.file.read_to_end(&mut bytes).await?;
        self.file.seek(std::io::SeekFrom::Start(0)).await?;
        Ok(bytes)
    }

    fn into_body(self) -> reqwest::Body {
        reqwest::Body::wrap_stream(futures::stream::unfold(self, |mut spool| async move {
            let mut buffer = vec![0; 64 << 10];
            match spool.file.read(&mut buffer).await {
                Ok(0) => None,
                Ok(read) => {
                    buffer.truncate(read);
                    Some((Ok::<_, io::Error>(Bytes::from(buffer)), spool))
                }
                Err(error) => Some((Err(error), spool)),
            }
        }))
    }
}

async fn spool_body(
    gw: &Gateway,
    body: Body,
    length: u32,
    permit: Option<OwnedSemaphorePermit>,
) -> Result<Spool, S3Error> {
    let named = tempfile::Builder::new()
        .prefix("upload-")
        .tempfile_in(&gw.spool)
        .map_err(bad_gateway)?;
    let (file, path) = named.into_parts();
    let mut file = tokio::fs::File::from_std(file);
    let mut stream = body.into_data_stream();
    let mut remaining = u64::from(length);
    let mut blake3 = blake3::Hasher::new();
    let mut sha256 = ring::digest::Context::new(&ring::digest::SHA256);
    loop {
        let next = tokio::time::timeout(gw.limits.body_idle, stream.next())
            .await
            .map_err(|_| {
                S3Error(
                    StatusCode::REQUEST_TIMEOUT,
                    "RequestTimeout",
                    "request body idle timeout".into(),
                )
            })?;
        let Some(chunk) = next else {
            break;
        };
        let chunk = chunk.map_err(|error| {
            S3Error(StatusCode::BAD_REQUEST, "IncompleteBody", error.to_string())
        })?;
        if chunk.len() as u64 > remaining {
            return Err(S3Error(
                StatusCode::BAD_REQUEST,
                "IncompleteBody",
                "request body exceeds Content-Length".into(),
            ));
        }
        remaining -= chunk.len() as u64;
        blake3.update(&chunk);
        sha256.update(&chunk);
        file.write_all(&chunk).await.map_err(bad_gateway)?;
    }
    if remaining != 0 {
        return Err(S3Error(
            StatusCode::BAD_REQUEST,
            "IncompleteBody",
            "request body is shorter than Content-Length".into(),
        ));
    }
    file.flush().await.map_err(bad_gateway)?;
    file.seek(std::io::SeekFrom::Start(0))
        .await
        .map_err(bad_gateway)?;
    Ok(Spool {
        file,
        _path: path,
        _permit: permit,
        len: length,
        blake3: blake3.finalize(),
        sha256: sigv4::hex(sha256.finish().as_ref()),
    })
}

fn hold_request(response: Response, permit: OwnedSemaphorePermit, deadline: Instant) -> Response {
    let (parts, body) = response.into_parts();
    let stream = futures::stream::unfold(
        (body.into_data_stream(), Some(permit), deadline),
        |(mut body, permit, deadline)| async move {
            let item = match tokio::time::timeout_at(deadline, body.next()).await {
                Ok(Some(Ok(bytes))) => Ok(bytes),
                Ok(Some(Err(error))) => Err(io::Error::other(error)),
                Ok(None) => return None,
                Err(_) => Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "total request timeout",
                )),
            };
            Some((item, (body, permit, deadline)))
        },
    );
    Response::from_parts(parts, Body::from_stream(stream))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::get;
    use std::convert::Infallible;

    fn test_gateway(spool: &Path, mut limits: Limits, upstream: String) -> Gateway {
        let _ = rustls::crypto::ring::default_provider().install_default();
        limits.max_pack_put = limits.max_pack_put.min(limits.body_budget);
        limits.max_snapshot_put = limits.max_snapshot_put.min(limits.body_budget);
        limits.max_other_body = limits.max_other_body.min(limits.body_budget);
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://localhost/anastro")
            .unwrap();
        Gateway::new(
            "workspaces",
            GatewayKey::new(b"a gateway key of at least 32 bytes"),
            Upstream {
                endpoint: upstream,
                access_key_id: "garage".into(),
                secret_access_key: "secret".into(),
                generation: 0,
            },
            pool.into(),
            limits,
            spool.to_owned(),
            Duration::from_secs(5),
        )
        .unwrap()
    }

    fn spool_entries(path: &Path) -> usize {
        std::fs::read_dir(path)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("upload-"))
            .count()
    }
    #[cfg(unix)]
    #[test]
    fn restart_cleanup_does_not_follow_symlinks() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let parent = tempfile::tempdir().unwrap();
        let spool = parent.path().join("spool");
        std::fs::create_dir(&spool).unwrap();
        let incomplete = spool.join("upload-incomplete");
        std::fs::write(&incomplete, b"partial").unwrap();
        let target = parent.path().join("keep");
        std::fs::write(&target, b"target").unwrap();
        symlink(&target, spool.join("upload-link")).unwrap();
        std::fs::write(spool.join("unrelated"), b"keep").unwrap();

        prepare_spool(&spool).unwrap();

        assert!(!incomplete.exists());
        assert!(!spool.join("upload-link").exists());
        assert_eq!(std::fs::read(target).unwrap(), b"target");
        assert_eq!(std::fs::read(spool.join("unrelated")).unwrap(), b"keep");
        assert_eq!(
            std::fs::metadata(&spool).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    #[tokio::test]
    async fn slow_and_cancelled_bodies_release_budget_and_spools_repeatedly() {
        for cancel in [false, true] {
            for _ in 0..10 {
                let dir = tempfile::tempdir().unwrap();
                let limits = Limits {
                    body_budget: 4,
                    body_idle: Duration::from_millis(20),
                    ..Limits::default()
                };
                let gateway = Arc::new(test_gateway(
                    dir.path(),
                    limits,
                    "http://127.0.0.1:1".into(),
                ));
                let permit = reserve_body(&gateway, 4).unwrap();
                assert_eq!(gateway.bodies.available_permits(), 0);
                assert!(reserve_body(&gateway, 1).is_err());
                let body =
                    Body::from_stream(futures::stream::pending::<Result<Bytes, Infallible>>());
                let task = tokio::spawn({
                    let gateway = gateway.clone();
                    async move { spool_body(&gateway, body, 4, permit).await }
                });
                while spool_entries(dir.path()) == 0 {
                    tokio::task::yield_now().await;
                }
                if cancel {
                    task.abort();
                    let _ = task.await;
                } else {
                    assert!(task.await.unwrap().is_err());
                }
                for _ in 0..20 {
                    if gateway.bodies.available_permits() == 4 && spool_entries(dir.path()) == 0 {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
                assert_eq!(gateway.bodies.available_permits(), 4);
                assert_eq!(spool_entries(dir.path()), 0);
            }
        }
    }

    #[tokio::test]
    async fn concurrent_slow_uploads_cannot_exceed_byte_budget_repeatedly() {
        for _ in 0..10 {
            let dir = tempfile::tempdir().unwrap();
            let limits = Limits {
                body_budget: 4,
                body_idle: Duration::from_secs(10),
                ..Limits::default()
            };
            let gateway = Arc::new(test_gateway(
                dir.path(),
                limits,
                "http://127.0.0.1:1".into(),
            ));
            let mut tasks = Vec::new();
            for _ in 0..4 {
                let permit = reserve_body(&gateway, 1).unwrap();
                let gateway = gateway.clone();
                let body =
                    Body::from_stream(futures::stream::pending::<Result<Bytes, Infallible>>());
                tasks.push(tokio::spawn(async move {
                    spool_body(&gateway, body, 1, permit).await
                }));
            }
            while spool_entries(dir.path()) != 4 {
                tokio::task::yield_now().await;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                for entry in std::fs::read_dir(dir.path()).unwrap() {
                    let entry = entry.unwrap();
                    assert_eq!(
                        entry.metadata().unwrap().permissions().mode() & 0o777,
                        0o600
                    );
                }
            }
            assert_eq!(gateway.bodies.available_permits(), 0);
            assert!(reserve_body(&gateway, 1).is_err());
            for task in tasks {
                task.abort();
                let _ = task.await;
            }
            assert_eq!(gateway.bodies.available_permits(), 4);
            assert_eq!(spool_entries(dir.path()), 0);
        }
    }

    #[tokio::test]
    async fn body_errors_release_budget_and_remove_spools_repeatedly() {
        for _ in 0..10 {
            let dir = tempfile::tempdir().unwrap();
            let limits = Limits {
                body_budget: 4,
                ..Limits::default()
            };
            let gateway = test_gateway(dir.path(), limits, "http://127.0.0.1:1".into());
            let permit = reserve_body(&gateway, 4).unwrap();
            let body = Body::from_stream(futures::stream::once(async {
                Err::<Bytes, _>(io::Error::other("disconnected"))
            }));
            assert!(spool_body(&gateway, body, 4, permit).await.is_err());
            assert_eq!(gateway.bodies.available_permits(), 4);
            assert_eq!(spool_entries(dir.path()), 0);
        }
    }

    #[tokio::test]
    async fn request_permit_lives_until_response_drop_repeatedly() {
        for _ in 0..10 {
            let requests = Arc::new(Semaphore::new(1));
            let permit = requests.clone().try_acquire_owned().unwrap();
            let response = Response::new(Body::from_stream(futures::stream::pending::<
                Result<Bytes, Infallible>,
            >()));
            let response = hold_request(response, permit, Instant::now() + Duration::from_secs(1));
            assert_eq!(requests.available_permits(), 0);
            assert!(requests.clone().try_acquire_owned().is_err());
            drop(response);
            assert_eq!(requests.available_permits(), 1);
        }
    }

    #[test]
    fn pack_and_snapshot_limits_are_distinct() {
        let mut headers = HeaderMap::new();
        headers.insert("content-length", HeaderValue::from_static("17"));
        assert!(content_length(&headers, true, 16).is_err());
        assert_eq!(content_length(&headers, true, 64).unwrap(), 17);
    }

    #[tokio::test]
    async fn total_request_deadline_releases_request_permit() {
        let requests = Arc::new(Semaphore::new(1));
        let permit = requests.clone().try_acquire_owned().unwrap();
        let response = Response::new(Body::from_stream(futures::stream::pending::<
            Result<Bytes, Infallible>,
        >()));
        let response = hold_request(response, permit, Instant::now() + Duration::from_millis(20));
        assert!(
            axum::body::to_bytes(response.into_body(), 1024)
                .await
                .is_err()
        );
        assert_eq!(requests.available_permits(), 1);
    }

    #[tokio::test]
    async fn upstream_header_and_body_deadlines_repeat() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = axum::Router::new()
            .route(
                "/slow-header",
                get(|| async {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    "late"
                }),
            )
            .route(
                "/slow-body",
                get(|| async {
                    Body::from_stream(futures::stream::pending::<Result<Bytes, Infallible>>())
                }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        for _ in 0..10 {
            let dir = tempfile::tempdir().unwrap();
            let limits = Limits {
                upstream_timeout: Duration::from_millis(20),
                response_idle: Duration::from_millis(20),
                ..Limits::default()
            };
            let gateway = test_gateway(dir.path(), limits, format!("http://{addr}"));
            let slow_header = forward(
                &gateway,
                "GET",
                "/slow-header",
                "",
                &[],
                sigv4::EMPTY_SHA256,
                reqwest::Body::default(),
                None,
            )
            .await;
            assert!(slow_header.is_err());

            let slow_body = forward(
                &gateway,
                "GET",
                "/slow-body",
                "",
                &[],
                sigv4::EMPTY_SHA256,
                reqwest::Body::default(),
                None,
            )
            .await
            .unwrap();
            assert!(
                axum::body::to_bytes(slow_body.into_body(), 1024)
                    .await
                    .is_err()
            );
        }
        server.abort();
    }

    #[test]
    fn accepts_only_origin_form_request_targets() {
        validate_request_target(&"/bucket/key?list-type=2".parse().unwrap()).unwrap();
        for raw in [
            "http://garage.example/bucket/key",
            "http://user@garage.example/bucket/key",
            "//garage.example/bucket/key",
            "/bucket/key?",
        ] {
            if let Ok(uri) = raw.parse::<Uri>() {
                assert!(validate_request_target(&uri).is_err(), "accepted {raw}");
            }
        }
    }

    #[test]
    fn rejects_ambiguous_raw_request_lines_and_headers() {
        assert!(canonical_http_head(
            b"GET /bucket/key?list-type=2 HTTP/1.1\r\nhost: garage.example\r\nx-amz-date: 20261114T120000Z\r\n\r\n"
        ));
        for head in [
            &b"GET http://garage.example/bucket/key HTTP/1.1\r\nhost: garage.example\r\n\r\n"[..],
            &b"GET http://user@garage.example/bucket/key HTTP/1.1\r\nhost: garage.example\r\n\r\n"
                [..],
            &b"GET //garage.example/bucket/key HTTP/1.1\r\nhost: garage.example\r\n\r\n"[..],
            &b"GET /bucket/key? HTTP/1.1\r\nhost: garage.example\r\n\r\n"[..],
            &b"GET /bucket/key#fragment HTTP/1.1\r\nhost: garage.example\r\n\r\n"[..],
            &b"GET /bucket/key HTTP/1.1\r\nHost: garage.example\r\n\r\n"[..],
            &b"GET /bucket/key HTTP/1.1\r\nhost: a\r\nhost: b\r\n\r\n"[..],
            &b"GET /bucket/key HTTP/1.1\r\nhost: a\r\n folded: b\r\n\r\n"[..],
            &b"GET /bucket/key HTTP/1.1\r\nhost:garage.example\r\n\r\n"[..],
            &b"GET /bucket/key HTTP/1.1\r\nhost:  garage.example\r\n\r\n"[..],
            &b"GET /bucket/key HTTP/1.1\r\nhost: garage.example \r\n\r\n"[..],
            &b"GET /bucket/key HTTP/1.1\r\nhost: garage\texample\r\n\r\n"[..],
        ] {
            assert!(!canonical_http_head(head));
        }
    }

    #[test]
    fn validates_each_page_of_an_org_scoped_list() {
        let scope = "o/01234567-89ab-cdef-0123-456789abcdef/";
        let encoded_scope = sigv4::encode(scope, true);
        let first = format!(
            "<ListBucketResult><EncodingType>url</EncodingType><Prefix>{encoded_scope}</Prefix><IsTruncated>true</IsTruncated><Contents><Key>{encoded_scope}packs%2Fa</Key></Contents><NextContinuationToken>page-2</NextContinuationToken></ListBucketResult>"
        );
        let second = format!(
            "<ListBucketResult><EncodingType>url</EncodingType><Prefix>{encoded_scope}</Prefix><IsTruncated>false</IsTruncated><Contents><Key>{encoded_scope}packs%2Fb</Key></Contents><CommonPrefixes><Prefix>{encoded_scope}snap%2F</Prefix></CommonPrefixes></ListBucketResult>"
        );
        validate_list_response(first.as_bytes(), scope).unwrap();
        validate_list_response(second.as_bytes(), scope).unwrap();
    }

    #[test]
    fn rejects_list_prefix_escape_and_noncanonical_keys() {
        let scope = "o/01234567-89ab-cdef-0123-456789abcdef/";
        for xml in [
            "<ListBucketResult><IsTruncated>false</IsTruncated><Contents><Key>o/another/key</Key></Contents></ListBucketResult>",
            "<ListBucketResult><EncodingType>url</EncodingType><IsTruncated>false</IsTruncated><Contents><Key>o%2fanother%2Fkey</Key></Contents></ListBucketResult>",
            "<!DOCTYPE x><ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>",
        ] {
            assert!(
                validate_list_response(xml.as_bytes(), scope).is_err(),
                "accepted {xml}"
            );
        }
        let repeated = format!(
            "<ListBucketResult><IsTruncated>false</IsTruncated><Contents><Key>{scope}packs//key</Key></Contents></ListBucketResult>"
        );
        assert!(validate_list_response(repeated.as_bytes(), scope).is_err());
    }

    #[test]
    fn rejects_malicious_or_inconsistent_continuation_tokens() {
        let scope = "o/01234567-89ab-cdef-0123-456789abcdef/";
        for xml in [
            "<ListBucketResult><IsTruncated>true</IsTruncated></ListBucketResult>",
            "<ListBucketResult><IsTruncated>false</IsTruncated><NextContinuationToken>surprise</NextContinuationToken></ListBucketResult>",
            "<ListBucketResult><IsTruncated>true</IsTruncated><NextContinuationToken>a</NextContinuationToken><NextContinuationToken>b</NextContinuationToken></ListBucketResult>",
            "<ListBucketResult><IsTruncated>true</IsTruncated><NextContinuationToken>e&#x301;</NextContinuationToken></ListBucketResult>",
        ] {
            assert!(
                validate_list_response(xml.as_bytes(), scope).is_err(),
                "accepted {xml}"
            );
        }
    }
}

#[cfg(test)]
mod response_policy_tests {
    use super::*;

    fn headers(values: &[(&str, &[u8])]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in values {
            headers.append(
                HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::from_bytes(value).unwrap(),
            );
        }
        headers
    }

    #[test]
    fn strips_hop_by_hop_and_connection_nominated_headers() {
        let upstream = headers(&[
            ("Connection", b"X-Secret, Keep-Alive"),
            ("connection", b"x-Other"),
            ("x-secret", b"one"),
            ("X-OTHER", b"two"),
            ("keep-alive", b"timeout=5"),
            ("proxy-authenticate", b"Basic"),
            ("proxy-authorization", b"secret"),
            ("te", b"trailers"),
            ("transfer-encoding", b"chunked"),
            ("etag", b"\"safe\""),
        ]);
        let (safe, _) = response_headers(StatusCode::OK, false, &upstream).unwrap();
        assert_eq!(safe.get("etag").unwrap(), "\"safe\"");
        for removed in [
            "connection",
            "x-secret",
            "x-other",
            "keep-alive",
            "proxy-authenticate",
            "proxy-authorization",
            "te",
            "transfer-encoding",
        ] {
            assert!(!safe.contains_key(removed), "{removed}");
        }
    }

    #[test]
    fn rejects_malformed_connection_tokens() {
        for value in [b"x-good,,x-other".as_slice(), b"x good", b"x-good,"] {
            let upstream = headers(&[("connection", value)]);
            assert_eq!(
                response_headers(StatusCode::OK, false, &upstream),
                Err("Garage returned malformed Connection tokens")
            );
        }
    }

    #[test]
    fn rejects_ambiguous_or_unsafe_framing() {
        for (values, error) in [
            (
                vec![
                    ("content-length", b"4".as_slice()),
                    ("content-length", b"5"),
                ],
                "Garage returned ambiguous Content-Length values",
            ),
            (
                vec![("content-length", b"4"), ("transfer-encoding", b"chunked")],
                "Garage returned conflicting response framing",
            ),
            (
                vec![("transfer-encoding", b"gzip")],
                "Garage returned unsafe Transfer-Encoding",
            ),
            (
                vec![("transfer-encoding", b"gzip, chunked")],
                "Garage returned unsafe Transfer-Encoding",
            ),
            (
                vec![
                    ("transfer-encoding", b"chunked"),
                    ("transfer-encoding", b"chunked"),
                ],
                "Garage returned unsafe Transfer-Encoding",
            ),
        ] {
            let upstream = headers(&values);
            assert_eq!(
                response_headers(StatusCode::OK, false, &upstream),
                Err(error)
            );
        }
    }

    #[test]
    fn rejects_trailers_upgrades_and_invalid_header_bytes() {
        for upstream in [
            headers(&[("trailer", b"x-checksum")]),
            headers(&[("upgrade", b"websocket")]),
            headers(&[("x-bad", b"obsolete\x80byte")]),
        ] {
            assert!(response_headers(StatusCode::OK, false, &upstream).is_err());
        }
        assert!(
            response_headers(StatusCode::SWITCHING_PROTOCOLS, false, &HeaderMap::new()).is_err()
        );
        assert!(HeaderValue::from_bytes(b"safe\r\nx-injected: yes").is_err());
        assert!(HeaderValue::from_bytes(b"nul\0byte").is_err());
        assert!(HeaderValue::from_bytes(b"delete\x7fbyte").is_err());
    }

    #[test]
    fn bounds_header_count_and_bytes() {
        let mut too_many = HeaderMap::new();
        for n in 0..=MAX_UPSTREAM_RESPONSE_HEADERS {
            too_many.insert(
                HeaderName::from_bytes(format!("x-{n}").as_bytes()).unwrap(),
                HeaderValue::from_static("v"),
            );
        }
        assert_eq!(
            response_headers(StatusCode::OK, false, &too_many),
            Err("too many Garage response headers")
        );

        let too_large = headers(&[(
            "x-large",
            &vec![b'a'; MAX_UPSTREAM_RESPONSE_HEADER_BYTES][..],
        )]);
        assert_eq!(
            response_headers(StatusCode::OK, false, &too_large),
            Err("Garage response headers are too large")
        );
    }

    #[test]
    fn rejects_every_redirect_without_exposing_location() {
        for location in [
            "http://garage.internal/other",
            "https://other.example/steal",
            "http://public.example/downgrade",
            "/anastro-workspaces/o/another-org/secret",
            "/loop",
            "/object?X-Amz-Credential=secret",
        ] {
            let upstream = headers(&[("location", location.as_bytes())]);
            assert_eq!(
                response_headers(StatusCode::TEMPORARY_REDIRECT, false, &upstream),
                Err("Garage returned a redirect")
            );
        }
    }

    #[test]
    fn keeps_safe_metadata_and_only_head_content_length() {
        let upstream = headers(&[
            ("content-length", b"05"),
            ("content-length", b"5"),
            ("content-type", b"application/octet-stream"),
            ("etag", b"\"abc\""),
        ]);
        let (get, body_length) = response_headers(StatusCode::OK, false, &upstream).unwrap();
        assert!(!get.contains_key(CONTENT_LENGTH));
        assert_eq!(body_length, Some(5));
        assert_eq!(get.get("content-type").unwrap(), "application/octet-stream");
        assert_eq!(get.get("etag").unwrap(), "\"abc\"");

        let (head, body_length) = response_headers(StatusCode::OK, true, &upstream).unwrap();
        assert_eq!(head.get(CONTENT_LENGTH).unwrap(), "5");
        assert_eq!(head.get_all(CONTENT_LENGTH).iter().count(), 1);
        assert_eq!(body_length, None);

        let nominated = headers(&[("connection", b"Content-Length"), ("content-length", b"5")]);
        let (safe, body_length) = response_headers(StatusCode::OK, false, &nominated).unwrap();
        assert!(!safe.contains_key(CONTENT_LENGTH));
        assert_eq!(body_length, None);

        let (not_modified, body_length) =
            response_headers(StatusCode::NOT_MODIFIED, false, &upstream).unwrap();
        assert_eq!(not_modified.get(CONTENT_LENGTH).unwrap(), "5");
        assert_eq!(body_length, None);
    }
}
