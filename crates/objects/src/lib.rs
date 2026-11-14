//! `anastrod objects`: the gateway in front of Garage for a `garage`
//! workspaces store (§12.5). It checks each S3 request's signature against
//! the credentials derived from the store's gateway key, lets each do only
//! what it may (readers read their org, presigned URLs store a DWFS object
//! once), and passes the request on to the local Garage signed with
//! Garage's own key, which never leaves the storage node.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anastro_config::GARAGE_REGION;
use anastro_objstore::garage::{self, Access, GatewayKey};
use anastro_objstore::sigv4::{self, Incoming, Refused};
use anyhow::Context;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures::TryStreamExt;
use time::OffsetDateTime;

#[derive(clap::Args, Debug)]
pub struct Args {
    /// The `[storage.<name>]` this gateway serves.
    #[arg(long, default_value = "workspaces")]
    pub store: String,
    /// Where clients' S3 requests come in.
    #[arg(long, default_value = "127.0.0.1:7449")]
    pub listen: SocketAddr,
    /// The node's secrets: the store's gateway key and Garage's key.
    #[arg(long, default_value = "/run/anastro/secrets")]
    pub secrets: PathBuf,
    /// The local Garage's S3 API.
    #[arg(long, default_value = "http://127.0.0.1:3900")]
    pub garage: String,
    /// The largest object a presigned PUT may store (it's held in memory
    /// until checked).
    #[arg(long, default_value_t = 1 << 30)]
    pub max_presigned_put: usize,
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
    max_presigned_put: usize,
    /// Keys a presigned PUT is checking and storing, so two can't both find
    /// one absent.
    storing: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl Gateway {
    pub fn new(store: &str, key: GatewayKey, upstream: Upstream, max_presigned_put: usize) -> Self {
        Self {
            store: store.into(),
            bucket: anastro_config::garage_bucket(store),
            key,
            upstream,
            http: reqwest::Client::new(),
            max_presigned_put,
            storing: Mutex::default(),
        }
    }

    pub fn router(self: Arc<Self>) -> axum::Router {
        axum::Router::new().fallback(handle).with_state(self)
    }
}

pub async fn run(args: Args) -> anyhow::Result<()> {
    let key = GatewayKey::load(&args.secrets, &args.store)?;
    let secret = |name: &str| -> anyhow::Result<String> {
        let path = args.secrets.join("storage").join(&args.store).join(name);
        let flat = args.secrets.join(format!("storage.{}.{name}", args.store));
        let path = if path.exists() { path } else { flat };
        Ok(std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?
            .trim_end()
            .to_owned())
    };
    let upstream = Upstream {
        endpoint: args.garage.trim_end_matches('/').into(),
        access_key_id: secret("garage_access_key_id")?,
        secret_access_key: secret("garage_secret_access_key")?,
    };
    let gateway = Arc::new(Gateway::new(
        &args.store,
        key,
        upstream,
        args.max_presigned_put,
    ));
    let listener = tokio::net::TcpListener::bind(args.listen)
        .await
        .with_context(|| format!("listening on {}", args.listen))?;
    tracing::info!(store = %args.store, listen = %args.listen, "serving the garage gateway");
    axum::serve(listener, gateway.router()).await?;
    Ok(())
}

async fn handle(State(gw): State<Arc<Gateway>>, req: Request) -> Response {
    match serve(&gw, req).await {
        Ok(r) => r,
        Err(e) => e.into_response(),
    }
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
            let payload = headers
                .iter()
                .find(|(k, _)| k == "x-amz-content-sha256")
                .map(|(_, v)| v.clone())
                .unwrap_or_else(|| "UNSIGNED-PAYLOAD".into());
            let body = reqwest::Body::wrap_stream(body.into_data_stream());
            forward(gw, method, path, &pairs, &headers, &payload, body).await
        }
        Access::PutOnce { key, pack } => {
            let body = axum::body::to_bytes(body, gw.max_presigned_put)
                .await
                .map_err(|_| {
                    S3Error(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "EntityTooLarge",
                        format!(
                            "a presigned PUT stores at most {} bytes",
                            gw.max_presigned_put
                        ),
                    )
                })?;
            put_once(gw, path, &key, pack, &headers, body).await
        }
    }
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
    let resp = out.send().await.map_err(bad_gateway)?;
    let mut answer = Response::builder().status(resp.status().as_u16());
    let h = answer.headers_mut().expect("a fresh builder");
    copy_headers(resp.headers(), h);
    answer
        .body(Body::from_stream(
            resp.bytes_stream().map_err(std::io::Error::other),
        ))
        .map_err(bad_gateway)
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
    body: Bytes,
) -> Result<Response, S3Error> {
    if let Some(id) = pack
        && blake3::hash(&body).as_bytes() != &id
    {
        return Err(S3Error(
            StatusCode::BAD_REQUEST,
            "BadDigest",
            "the body isn't the pack its key names".into(),
        ));
    }
    let lock = {
        let mut storing = gw.storing.lock().expect("not poisoned");
        storing.entry(key.to_owned()).or_default().clone()
    };
    let held = lock.lock().await;
    let result = async {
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
        let sha = sigv4::hex(ring::digest::digest(&ring::digest::SHA256, &body).as_ref());
        let passed: Vec<(String, String)> = headers
            .iter()
            .filter(|(k, _)| k == "content-type" || k == "content-md5")
            .cloned()
            .chain([("content-length".to_owned(), body.len().to_string())])
            .collect();
        forward(
            gw,
            "PUT",
            path,
            &[],
            &passed,
            &sha,
            reqwest::Body::from(body),
        )
        .await
    }
    .await;
    drop(held);
    drop(lock);
    let mut storing = gw.storing.lock().expect("not poisoned");
    if storing.get(key).is_some_and(|l| Arc::strong_count(l) == 1) {
        storing.remove(key);
    }
    result
}
