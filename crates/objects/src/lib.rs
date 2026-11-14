//! `anastrod objects`: the gateway in front of Garage for a `garage`
//! workspaces store (§12.5). It checks each S3 request's signature against
//! the credentials derived from the store's gateway key, lets each do only
//! what it may (readers read their org, presigned URLs store a DWFS object
//! once), and passes the request on to the local Garage signed with
//! Garage's own key, which never leaves the storage node.

mod admin;
mod prepare;

use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anastro_config::GARAGE_REGION;
use anastro_objstore::garage::{self, Access, GatewayKey};
use anastro_objstore::sigv4::{self, Incoming, Refused};
use anyhow::Context;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures::{Stream, StreamExt};
use tempfile::TempPath;
use time::OffsetDateTime;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::{OwnedMutexGuard, OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;

pub use admin::LayoutArgs;
pub use prepare::{PrepareArgs, prepare};

pub const DEFAULT_CONNECTIONS: usize = 128;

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
    #[command(flatten)]
    pub layout: admin::LayoutArgs,
}

/// Garage's S3 API and the key the gateway signs with there.
#[derive(Clone)]
pub struct Upstream {
    pub endpoint: String,
    pub access_key_id: String,
    pub secret_access_key: String,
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
    upstream: Upstream,
    http: reqwest::Client,
    limits: Limits,
    spool: PathBuf,
    connections: Arc<Semaphore>,
    requests: Arc<Semaphore>,
    bodies: Arc<Semaphore>,
    /// Keys a presigned PUT is checking and storing, so two can't both find
    /// one absent.
    storing: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
}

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
        limits: Limits,
        spool: PathBuf,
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
        Ok(Self {
            store: store.into(),
            bucket: anastro_config::garage_bucket(store),
            key,
            upstream,
            http: reqwest::Client::builder()
                .connect_timeout(limits.upstream_timeout)
                .build()?,
            connections: Arc::new(Semaphore::new(limits.connections)),
            requests: Arc::new(Semaphore::new(limits.requests)),
            bodies: Arc::new(Semaphore::new(limits.body_budget as usize)),
            limits,
            spool,
            storing: Arc::default(),
        })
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

pub async fn run(args: Args) -> anyhow::Result<()> {
    let key = GatewayKey::load(&args.secrets, &args.store)?;
    let upstream = Upstream {
        endpoint: args.garage.trim_end_matches('/').into(),
        access_key_id: secret(&args.secrets, &args.store, "garage_access_key_id")?,
        secret_access_key: secret(&args.secrets, &args.store, "garage_secret_access_key")?,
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
    let gateway = Arc::new(Gateway::new(
        &args.store,
        key,
        upstream.clone(),
        limits,
        args.spool.clone(),
    )?);
    let admin = admin::Admin::new(&args, &upstream)?;
    tokio::spawn(admin.run());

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
    anastro_iroh_transport::serve_forwarded_admitted(listener, router, admission).await;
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
        Refused::Malformed(_) => "AuthorizationHeaderMalformed",
        Refused::Streaming => "NotImplemented",
        Refused::Skewed => "RequestTimeTooSkewed",
        Refused::Expired => "AccessDenied",
        Refused::Mismatch => "SignatureDoesNotMatch",
    };
    let status = match r {
        Refused::Streaming => StatusCode::NOT_IMPLEMENTED,
        Refused::Malformed(_) => StatusCode::BAD_REQUEST,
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

async fn serve(gw: &Gateway, req: Request) -> Result<Response, S3Error> {
    let (parts, body) = req.into_parts();
    let headers: Vec<(String, String)> = parts
        .headers
        .iter()
        .filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned())))
        .collect();
    let method = parts.method.as_str();
    let path = parts.uri.path();
    let query = parts.uri.query().unwrap_or("");
    let incoming = Incoming {
        method,
        path,
        query,
        headers: &headers,
    };
    let signer = sigv4::parse(&incoming).map_err(refused)?;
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
    sigv4::verify(&incoming, &signer, &secret, now).map_err(refused)?;
    let pairs = incoming.query_pairs();
    let access = garage::authorize(grant, signer.presigned, &gw.bucket, method, path, &pairs)
        .map_err(|why| S3Error(StatusCode::FORBIDDEN, "AccessDenied", why.into()))?;
    match access {
        Access::Forward => {
            let limit = body_limit(gw, path);
            let length = content_length(&parts.headers, false, limit)?;
            let permit = reserve_body(gw, length)?;
            let payload = headers
                .iter()
                .find(|(k, _)| k == "x-amz-content-sha256")
                .map(|(_, v)| v.clone())
                .unwrap_or_else(|| "UNSIGNED-PAYLOAD".into());
            let body = reqwest::Body::wrap_stream(admitted_body(
                body,
                length,
                permit,
                gw.limits.body_idle,
            ));
            forward(gw, method, path, &pairs, &headers, &payload, body).await
        }
        Access::PutOnce { key, pack } => {
            let limit = if pack.is_some() {
                gw.limits.max_pack_put
            } else {
                gw.limits.max_snapshot_put
            };
            let length = content_length(&parts.headers, true, limit)?;
            put_once(gw, path, &key, pack, &headers, body, length).await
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

/// `req` to Garage with Garage's signature, and its answer as it comes.
#[allow(clippy::too_many_arguments)]
async fn forward(
    gw: &Gateway,
    method: &str,
    path: &str,
    pairs: &[(String, String)],
    headers: &[(String, String)],
    payload: &str,
    body: reqwest::Body,
) -> Result<Response, S3Error> {
    let up = &gw.upstream;
    let query = sigv4::canonical_query(pairs);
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
        &query,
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
        .map_err(bad_gateway)?;
    let mut answer = Response::builder().status(resp.status().as_u16());
    let h = answer.headers_mut().expect("a fresh builder");
    copy_headers(resp.headers(), h);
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
    answer.body(Body::from_stream(stream)).map_err(bad_gateway)
}

fn copy_headers(from: &reqwest::header::HeaderMap, to: &mut HeaderMap) {
    for (k, v) in from {
        if matches!(
            k.as_str(),
            "connection" | "keep-alive" | "transfer-encoding" | "upgrade"
        ) {
            continue;
        }
        if let (Ok(k), Ok(v)) = (
            HeaderName::from_bytes(k.as_str().as_bytes()),
            HeaderValue::from_bytes(v.as_bytes()),
        ) {
            to.append(k, v);
        }
    }
}

/// Store `key` only if Garage doesn't have it, and a pack only if `body` is
/// what its ID says (§12.5): what `If-None-Match: *` does at R2 and S3.
async fn put_once(
    gw: &Gateway,
    path: &str,
    key: &str,
    pack: Option<[u8; 32]>,
    headers: &[(String, String)],
    body: Body,
    length: u32,
) -> Result<Response, S3Error> {
    let lock = {
        let mut storing = gw.storing.lock().expect("not poisoned");
        storing.entry(key.to_owned()).or_default().clone()
    };
    let held = lock.clone().lock_owned().await;
    let _key = KeyGuard {
        storing: gw.storing.clone(),
        key: key.to_owned(),
        lock,
        held: Some(held),
    };
    let permit = reserve_body(gw, length)?;
    let spool = spool_body(gw, body, length, permit).await?;
    if let Some(id) = pack
        && spool.blake3.as_bytes() != &id
    {
        return Err(S3Error(
            StatusCode::BAD_REQUEST,
            "BadDigest",
            "the body isn't the pack its key names".into(),
        ));
    }
    async {
        let head = forward(
            gw,
            "HEAD",
            path,
            &[],
            &[],
            sigv4::EMPTY_SHA256,
            reqwest::Body::from(Bytes::new()),
        )
        .await?;
        match head.status() {
            StatusCode::NOT_FOUND => {}
            s if s.is_success() => {
                return Err(S3Error(
                    StatusCode::PRECONDITION_FAILED,
                    "PreconditionFailed",
                    "the object is already stored".into(),
                ));
            }
            s => return Err(bad_gateway(format!("HEAD answered {s}"))),
        }
        let passed: Vec<(String, String)> = headers
            .iter()
            .filter(|(k, _)| k == "content-type" || k == "content-md5")
            .cloned()
            .chain([("content-length".to_owned(), spool.len.to_string())])
            .collect();
        let sha256 = spool.sha256.clone();
        forward(gw, "PUT", path, &[], &passed, &sha256, spool.into_body()).await
    }
    .await
}

struct KeyGuard {
    storing: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    key: String,
    lock: Arc<tokio::sync::Mutex<()>>,
    held: Option<OwnedMutexGuard<()>>,
}

impl Drop for KeyGuard {
    fn drop(&mut self) {
        self.held.take();
        let mut storing = self.storing.lock().expect("not poisoned");
        if storing
            .get(&self.key)
            .is_some_and(|lock| Arc::ptr_eq(lock, &self.lock) && Arc::strong_count(lock) == 2)
        {
            storing.remove(&self.key);
        }
    }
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
        Gateway::new(
            "workspaces",
            GatewayKey::new(b"a gateway key of at least 32 bytes"),
            Upstream {
                endpoint: upstream,
                access_key_id: "garage".into(),
                secret_access_key: "secret".into(),
            },
            limits,
            spool.to_owned(),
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
                &[],
                &[],
                sigv4::EMPTY_SHA256,
                reqwest::Body::default(),
            )
            .await;
            assert!(slow_header.is_err());

            let slow_body = forward(
                &gateway,
                "GET",
                "/slow-body",
                &[],
                &[],
                sigv4::EMPTY_SHA256,
                reqwest::Body::default(),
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
}
