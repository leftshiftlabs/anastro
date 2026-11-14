//! The gateway in front of a stand-in Garage that checks the gateway's own
//! signature and keeps objects in memory, and, with `ANASTRO_TEST_GARAGE`
//! (`just garage-test`), in front of a real one.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anastro_config::Store;
use anastro_objects::{Gateway, Limits, Upstream};
use anastro_objstore::garage::GatewayKey;
use anastro_objstore::sigv4::{self, Incoming};
use anastro_objstore::{
    Minter, ObjectStoreExt, Root, TempCredentials, object_store, pack_key, snapshot_key,
};
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use bytes::Bytes;
use futures::TryStreamExt;
use object_store::path::Path;
use time::OffsetDateTime;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

const GARAGE_KEY: &str = "GKgarage";
const GARAGE_SECRET: &str = "garage-secret";

#[derive(Default)]
struct GarageData {
    objects: HashMap<String, Bytes>,
}

type Objects = Arc<Mutex<GarageData>>;

/// What the stand-in Garage answers: only requests the gateway signed.
async fn garage(State(objects): State<Objects>, req: Request) -> axum::response::Response {
    let (parts, body) = req.into_parts();
    let headers: Vec<(String, String)> = parts
        .headers
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_str().unwrap().to_owned()))
        .collect();
    let Ok(incoming) = sigv4::canonicalize(Incoming {
        method: parts.method.as_str(),
        path: parts.uri.path(),
        query: parts.uri.query().unwrap_or(""),
        headers: &headers,
    }) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Ok(signer) = sigv4::parse(&incoming) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    if signer.access_key_id != GARAGE_KEY
        || sigv4::verify(&incoming, &signer, GARAGE_SECRET, OffsetDateTime::now_utc()).is_err()
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    if parts.method == "GET" && incoming.key().is_none() {
        let get = |name: &str| {
            incoming
                .query_pairs()
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        };
        if get("list-type") == Some("2") {
            let prefix = get("prefix").unwrap_or("");
            let token = get("continuation-token");
            let bucket = incoming.bucket().unwrap();
            let base = format!("/{bucket}/");
            let objects = objects.lock().unwrap();
            let mut keys: Vec<_> = objects
                .objects
                .keys()
                .filter_map(|key| key.strip_prefix(&base))
                .filter(|key| key.starts_with(prefix))
                .map(ToOwned::to_owned)
                .collect();
            keys.sort();
            if token == Some("escape") {
                keys = vec!["o/another-org/packs/secret".into()];
            }
            let start = usize::from(token == Some("page-2"));
            let page = keys.get(start);
            let more = start + usize::from(page.is_some()) < keys.len();
            let contents = page.map_or_else(String::new, |key| {
                format!(
                    "<Contents><Key>{key}</Key><LastModified>2015-10-21T07:28:00Z</LastModified><ETag>\"etag\"</ETag><Size>1</Size></Contents>"
                )
            });
            let next = if more {
                "<NextContinuationToken>page-2</NextContinuationToken>"
            } else {
                ""
            };
            return (
                [("content-type", "application/xml")],
                format!(
                    "<ListBucketResult><Name>{bucket}</Name><Prefix>{prefix}</Prefix><IsTruncated>{more}</IsTruncated>{contents}{next}</ListBucketResult>"
                ),
            )
                .into_response();
        }
    }
    let key = match (incoming.bucket(), incoming.key()) {
        (Some(bucket), Some(key)) => format!("/{bucket}/{key}"),
        (Some(bucket), None) => format!("/{bucket}"),
        _ => "/".to_owned(),
    };
    let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    let mut objects = objects.lock().unwrap();
    match parts.method.as_str() {
        "PUT" => {
            let tag = etag(&body);
            objects.objects.insert(key, body);
            [("etag", tag)].into_response()
        }
        "GET" | "HEAD" => match objects.objects.get(&key) {
            Some(b) if parts.method == "GET" => ([("etag", etag(b))], b.clone()).into_response(),
            Some(b) => [
                ("etag", etag(b)),
                ("content-length", b.len().to_string()),
                ("last-modified", "Wed, 21 Oct 2015 07:28:00 GMT".into()),
            ]
            .into_response(),
            None => StatusCode::NOT_FOUND.into_response(),
        },
        "DELETE" => {
            objects.objects.remove(&key);
            StatusCode::NO_CONTENT.into_response()
        }
        _ => StatusCode::NOT_IMPLEMENTED.into_response(),
    }
}

fn etag(b: &[u8]) -> String {
    format!("\"{}\"", &blake3::hash(b).to_hex()[..32])
}

async fn serve(router: axum::Router) -> String {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await });
    format!("http://{addr}")
}

fn garage_store() -> Store {
    toml::from_str("provider = \"garage\"").unwrap()
}

struct Setup {
    root: Root,
    minter: Minter,
    objects: Objects,
    _spool: tempfile::TempDir,
    upstream: String,
    gateway_key: GatewayKey,
}

async fn setup() -> Setup {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let objects = Objects::default();
    let upstream = serve(
        axum::Router::new()
            .fallback(garage)
            .with_state(objects.clone()),
    )
    .await;
    let key = GatewayKey::new(b"a gateway key of at least 32 bytes");
    let spool = tempfile::tempdir().unwrap();
    let gateway = Arc::new(
        Gateway::new(
            "workspaces",
            key.clone(),
            Upstream {
                endpoint: upstream.clone(),
                access_key_id: GARAGE_KEY.into(),
                secret_access_key: GARAGE_SECRET.into(),
            },
            Limits {
                max_pack_put: 1 << 20,
                max_snapshot_put: 1 << 20,
                ..Limits::default()
            },
            spool.path().to_owned(),
        )
        .unwrap(),
    );
    let url = serve(gateway.router()).await;
    let root = Root::garage("workspaces", &garage_store(), &key).with_gateway(&url);
    let minter = Minter::garage(root.clone(), key.clone()).unwrap();
    Setup {
        root,
        minter,
        objects,
        _spool: spool,
        upstream,
        gateway_key: key,
    }
}

fn stored(objects: &Objects, key: &str) -> Option<Bytes> {
    objects
        .lock()
        .unwrap()
        .objects
        .get(&format!("/anastro-workspaces/{key}"))
        .cloned()
}

fn snapshot() -> (String, Bytes) {
    use anastro_dwfs_engine::crypto::{Key32, MetaKeys};
    use anastro_dwfs_engine::ids::NodeId;
    use anastro_dwfs_engine::snapshot::{RefManifest, RootRef, SnapshotBody};

    let body = SnapshotBody {
        root: RootRef {
            id: NodeId([1; 32]),
            loc: None,
        },
        next_ino: 2,
        sealed_at_ns: 0,
        org: Uuid::nil(),
        lineage: Uuid::nil(),
        branch: None,
        prefetch: Vec::new(),
    };
    let (id, bytes) = anastro_dwfs_engine::snapshot::build(
        &MetaKeys::new(&Key32::from_bytes([3; 32])),
        None,
        1,
        &RefManifest::default(),
        &body,
    );
    (id.to_hex(), Bytes::from(bytes))
}

#[tokio::test]
async fn root_credentials_reach_garage_with_its_own_key() {
    let s = setup().await;
    let store = s.root.object_store().unwrap();
    let path = Path::from("o/x/some object");
    store
        .put(&path, Bytes::from_static(b"hello").into())
        .await
        .unwrap();
    assert_eq!(
        stored(&s.objects, "o/x/some object").as_deref(),
        Some(&b"hello"[..])
    );
    let got = store.get(&path).await.unwrap().bytes().await.unwrap();
    assert_eq!(&got[..], b"hello");
}

#[tokio::test]
async fn readers_read_their_org_only() {
    let s = setup().await;
    let store = s.root.object_store().unwrap();
    let (org, other) = (Uuid::now_v7(), Uuid::now_v7());
    for o in [org, other] {
        store
            .put(
                &Path::from(format!("o/{o}/packs/p")),
                Bytes::from(o.to_string()).into(),
            )
            .await
            .unwrap();
    }
    store
        .put(
            &Path::from(format!("o/{org}/packs/q")),
            Bytes::from_static(b"second").into(),
        )
        .await
        .unwrap();
    let until = OffsetDateTime::now_utc() + Duration::from_secs(60);
    let creds = s.minter.mint(org, until).await.unwrap();
    let TempCredentials::S3 {
        prefix,
        session_token,
        ..
    } = &creds
    else {
        panic!("S3 credentials")
    };
    assert_eq!(prefix, &format!("o/{org}/"));
    assert!(session_token.is_none());
    let reader = anastro_objstore::reader(&creds).unwrap();
    let got = reader
        .get(&Path::from("packs/p"))
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(got, Bytes::from(org.to_string()));
    let mut listed = reader.list(None).try_collect::<Vec<_>>().await.unwrap();
    listed.sort_by(|a, b| a.location.cmp(&b.location));
    assert_eq!(
        listed
            .iter()
            .map(|object| object.location.as_ref())
            .collect::<Vec<_>>(),
        ["packs/p", "packs/q"]
    );

    // The same credentials straight at the bucket: no writes, no other org.
    let TempCredentials::S3 {
        endpoint,
        access_key_id,
        secret_access_key,
        ..
    } = &creds
    else {
        unreachable!()
    };
    let raw = object_store::aws::AmazonS3Builder::new()
        .with_endpoint(endpoint)
        .with_region("garage")
        .with_bucket_name("anastro-workspaces")
        .with_access_key_id(access_key_id)
        .with_secret_access_key(secret_access_key)
        .with_allow_http(true)
        .build()
        .unwrap();
    let theirs = Path::from(format!("o/{other}/packs/p"));
    assert!(raw.get(&theirs).await.is_err());
    assert!(
        raw.delete(&Path::from(format!("o/{org}/packs/p")))
            .await
            .is_err()
    );
    assert!(
        raw.put(&Path::from(format!("o/{org}/packs/r")), Bytes::new().into())
            .await
            .is_err()
    );
    assert!(stored(&s.objects, &format!("o/{org}/packs/p")).is_some());
    assert!(stored(&s.objects, &format!("o/{org}/packs/r")).is_none());

    // A continuation token is opaque, so the gateway checks every returned
    // key on every page. This stand-in token makes Garage try to escape.
    let TempCredentials::S3 {
        region,
        bucket,
        prefix,
        endpoint,
        access_key_id,
        secret_access_key,
        ..
    } = &creds
    else {
        unreachable!()
    };
    let query = sigv4::canonical_query(&[
        ("continuation-token".into(), "escape".into()),
        ("list-type".into(), "2".into()),
        ("prefix".into(), prefix.clone()),
    ]);
    let path = format!("/{bucket}");
    let host = endpoint.split_once("://").unwrap().1;
    let signed = sigv4::sign_headers(
        &sigv4::Credentials {
            access_key_id,
            secret_access_key,
            session_token: None,
        },
        &sigv4::Scope {
            region,
            service: "s3",
        },
        "GET",
        host,
        &path,
        &query,
        &[],
        b"",
        OffsetDateTime::now_utc(),
    );
    let mut request = reqwest::Client::new().get(format!("{endpoint}{path}?{query}"));
    for (name, value) in signed {
        request = request.header(name, value);
    }
    let escaped = request.send().await.unwrap();
    assert_eq!(escaped.status(), StatusCode::BAD_GATEWAY);
    assert!(
        escaped
            .text()
            .await
            .unwrap()
            .contains("outside the reader's org")
    );
}

#[tokio::test]
async fn presigned_puts_store_a_matching_pack_once() {
    let s = setup().await;
    let http = reqwest::Client::new();
    let org = Uuid::now_v7();
    let pack = Bytes::from_static(b"the pack's bytes");
    let id = blake3::hash(&pack).to_hex().to_string();
    let put = s
        .minter
        .presign_put(org, &id, Duration::from_secs(60))
        .unwrap();
    assert!(put.url.starts_with(&s.root_url()), "{}", put.url);
    anastro_objstore::put_presigned(&http, &put, pack.clone())
        .await
        .unwrap();
    assert_eq!(stored(&s.objects, &pack_key(org, &id)), Some(pack.clone()));

    // Again: 412, which counts as stored; other bytes don't get that far.
    for (body, status) in [(pack.clone(), 412), (Bytes::from_static(b"other"), 400)] {
        let mut again = http.put(&put.url).body(body);
        for (k, v) in &put.headers {
            again = again.header(k, v);
        }
        assert_eq!(again.send().await.unwrap().status(), status);
    }
    assert_eq!(stored(&s.objects, &pack_key(org, &id)), Some(pack.clone()));

    // Another pack's URL with these bytes.
    let wrong = "0".repeat(64);
    let put = s
        .minter
        .presign_put(org, &wrong, Duration::from_secs(60))
        .unwrap();
    let mut req = http.put(&put.url).body(pack.clone());
    for (k, v) in &put.headers {
        req = req.header(k, v);
    }
    let resp = req.send().await.unwrap();
    assert_eq!(resp.status(), 400);
    assert!(resp.text().await.unwrap().contains("BadDigest"));
    assert!(stored(&s.objects, &pack_key(org, &wrong)).is_none());

    // The URL stores; it doesn't read.
    assert!(
        http.get(&put.url)
            .send()
            .await
            .unwrap()
            .status()
            .is_client_error()
    );
}

#[tokio::test]
async fn presigned_puts_authenticate_snapshot_identity() {
    let s = setup().await;
    let http = reqwest::Client::new();
    let org = Uuid::now_v7();
    let (id, bytes) = snapshot();
    let put = s
        .minter
        .presign_object(&snapshot_key(org, &id), Duration::from_secs(60))
        .unwrap();

    anastro_objstore::put_presigned(&http, &put, bytes.clone())
        .await
        .unwrap();
    assert_eq!(
        stored(&s.objects, &snapshot_key(org, &id)),
        Some(bytes.clone())
    );

    // Verification needs no process-local record. A new gateway sees the
    // canonical object and treats the identical upload as already stored.
    let restarted = Arc::new(Gateway::new(
        "workspaces",
        s.gateway_key.clone(),
        Upstream {
            endpoint: s.upstream.clone(),
            access_key_id: GARAGE_KEY.into(),
            secret_access_key: GARAGE_SECRET.into(),
        },
        1 << 20,
    ));
    let restarted_url = serve(restarted.router()).await;
    let restarted_root =
        Root::garage("workspaces", &garage_store(), &s.gateway_key).with_gateway(&restarted_url);
    let restarted_minter = Minter::garage(restarted_root, s.gateway_key.clone()).unwrap();
    let restarted_put = restarted_minter
        .presign_object(&snapshot_key(org, &id), Duration::from_secs(60))
        .unwrap();
    let mut restarted_retry = http.put(&restarted_put.url).body(bytes.clone());
    for (k, v) in &restarted_put.headers {
        restarted_retry = restarted_retry.header(k, v);
    }
    assert_eq!(
        restarted_retry.send().await.unwrap().status(),
        StatusCode::PRECONDITION_FAILED
    );

    let mut retry = http.put(&put.url).body(bytes.clone());
    for (k, v) in &put.headers {
        retry = retry.header(k, v);
    }
    assert_eq!(
        retry.send().await.unwrap().status(),
        StatusCode::PRECONDITION_FAILED
    );

    for (claimed, body) in [
        ("0".repeat(64), bytes.clone()),
        ("1".repeat(64), Bytes::from_static(b"not a snapshot")),
    ] {
        let key = snapshot_key(org, &claimed);
        let put = s
            .minter
            .presign_object(&key, Duration::from_secs(60))
            .unwrap();
        let mut req = http.put(&put.url).body(body);
        for (k, v) in &put.headers {
            req = req.header(k, v);
        }
        assert_eq!(req.send().await.unwrap().status(), StatusCode::BAD_REQUEST);
        assert!(stored(&s.objects, &key).is_none());
    }
}

#[tokio::test]
async fn two_gateways_cannot_publish_conflicting_snapshot_bytes() {
    let objects = Objects::default();
    let upstream = serve(
        axum::Router::new()
            .fallback(garage)
            .with_state(objects.clone()),
    )
    .await;
    let key = GatewayKey::new(b"a gateway key of at least 32 bytes");
    let mut minters = Vec::new();
    for _ in 0..2 {
        let gateway = Arc::new(Gateway::new(
            "workspaces",
            key.clone(),
            Upstream {
                endpoint: upstream.clone(),
                access_key_id: GARAGE_KEY.into(),
                secret_access_key: GARAGE_SECRET.into(),
            },
            1 << 20,
        ));
        let url = serve(gateway.router()).await;
        let root = Root::garage("workspaces", &garage_store(), &key).with_gateway(&url);
        minters.push(Minter::garage(root, key.clone()).unwrap());
    }

    let org = Uuid::now_v7();
    let (id, valid) = snapshot();
    let key = snapshot_key(org, &id);
    let puts: Vec<_> = minters
        .iter()
        .map(|m| m.presign_object(&key, Duration::from_secs(60)).unwrap())
        .collect();
    let mut invalid = valid.to_vec();
    invalid.push(0);
    let http = reqwest::Client::new();
    let send = |put: &anastro_objstore::PresignedPut, body: Bytes| {
        let mut req = http.put(&put.url).body(body);
        for (k, v) in &put.headers {
            req = req.header(k, v);
        }
        req.send()
    };
    let (good, bad) = tokio::join!(
        send(&puts[0], valid.clone()),
        send(&puts[1], invalid.into())
    );
    assert!(good.unwrap().status().is_success());
    assert_eq!(bad.unwrap().status(), StatusCode::BAD_REQUEST);
    assert_eq!(stored(&objects, &key), Some(valid));
}

#[tokio::test]
async fn unknown_keys_and_regions_are_refused() {
    let s = setup().await;
    let url = s.root_url();
    let store = |key: &str, region: &str| {
        object_store::aws::AmazonS3Builder::new()
            .with_endpoint(&url)
            .with_region(region)
            .with_bucket_name("anastro-workspaces")
            .with_access_key_id(key)
            .with_secret_access_key("whatever")
            .with_allow_http(true)
            .build()
            .unwrap()
    };
    let p = Path::from("o/x/y");
    let e = store("root.workspaces", "garage")
        .get(&p)
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("SignatureDoesNotMatch"), "{e}");
    let e = store("AKIAEXAMPLE", "garage")
        .get(&p)
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("InvalidAccessKeyId"), "{e}");
    let e = store("root.workspaces", "us-east-1")
        .get(&p)
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("region"), "{e}");
    let unsigned = reqwest::get(format!("{url}/anastro-workspaces/o/x/y"))
        .await
        .unwrap();
    assert_eq!(unsigned.status(), 403);
}

#[derive(Default)]
struct RedirectState {
    destination: Mutex<String>,
    hits: AtomicUsize,
}

async fn redirecting_garage(
    State(state): State<Arc<RedirectState>>,
    req: Request,
) -> axum::response::Response {
    assert!(req.headers().contains_key("authorization"));
    state.hits.fetch_add(1, Ordering::SeqCst);
    (
        StatusCode::TEMPORARY_REDIRECT,
        [("location", state.destination.lock().unwrap().clone())],
    )
        .into_response()
}

#[tokio::test]
async fn signed_redirects_never_leave_the_garage_origin() {
    let target_hits = Arc::new(AtomicUsize::new(0));
    let target = {
        let target_hits = target_hits.clone();
        serve(axum::Router::new().fallback(move || {
            let target_hits = target_hits.clone();
            async move {
                target_hits.fetch_add(1, Ordering::SeqCst);
                StatusCode::NO_CONTENT
            }
        }))
        .await
    };
    let redirects = Arc::new(RedirectState {
        destination: Mutex::new(format!("{target}/steal")),
        ..RedirectState::default()
    });
    let upstream = serve(
        axum::Router::new()
            .fallback(redirecting_garage)
            .with_state(redirects.clone()),
    )
    .await;
    let key = GatewayKey::new(b"a gateway key of at least 32 bytes");
    let gateway = Arc::new(Gateway::new(
        "workspaces",
        key.clone(),
        Upstream {
            endpoint: upstream.clone(),
            access_key_id: GARAGE_KEY.into(),
            secret_access_key: GARAGE_SECRET.into(),
        },
        1 << 20,
    ));
    let gateway_url = serve(gateway.router()).await;
    let root = Root::garage("workspaces", &garage_store(), &key).with_gateway(&gateway_url);
    let minter = Minter::garage(root, key).unwrap();
    let http = reqwest::Client::new();

    for (n, destination) in [
        format!("{target}/steal"),
        format!("{upstream}/anastro-workspaces/loop"),
    ]
    .into_iter()
    .enumerate()
    {
        *redirects.destination.lock().unwrap() = destination.clone();
        let body = Bytes::from(format!("pack {n}"));
        let id = blake3::hash(&body).to_hex().to_string();
        let put = minter
            .presign_put(Uuid::now_v7(), &id, Duration::from_secs(60))
            .unwrap();
        let mut request = http.put(&put.url).body(body);
        for (name, value) in put.headers {
            request = request.header(name, value);
        }
        let response = request.send().await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        let error = response.text().await.unwrap();
        assert!(error.contains("Garage returned a redirect"), "{error}");
        assert!(!error.contains(&destination), "{error}");
    }
    assert_eq!(redirects.hits.load(Ordering::SeqCst), 2);
    assert_eq!(target_hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn malformed_upstream_header_lines_fail_closed() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let server_hits = hits.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            server_hits.fetch_add(1, Ordering::SeqCst);
            let mut request = vec![0; 16 * 1024];
            let _ = stream.read(&mut request).await;
            let _ = stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nX-Safe: yes\rX-Injected: no\r\nContent-Length: 0\r\n\r\n",
                )
                .await;
        }
    });
    let key = GatewayKey::new(b"a gateway key of at least 32 bytes");
    let gateway = Arc::new(Gateway::new(
        "workspaces",
        key.clone(),
        Upstream {
            endpoint: format!("http://{addr}"),
            access_key_id: GARAGE_KEY.into(),
            secret_access_key: GARAGE_SECRET.into(),
        },
        1 << 20,
    ));
    let gateway_url = serve(gateway.router()).await;
    let root = Root::garage("workspaces", &garage_store(), &key).with_gateway(&gateway_url);
    let minter = Minter::garage(root, key).unwrap();
    let body = Bytes::from_static(b"malformed response test");
    let id = blake3::hash(&body).to_hex().to_string();
    let put = minter
        .presign_put(Uuid::now_v7(), &id, Duration::from_secs(60))
        .unwrap();
    let mut request = reqwest::Client::new().put(&put.url).body(body);
    for (name, value) in put.headers {
        request = request.header(name, value);
    }
    let response = request.send().await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    let error = response.text().await.unwrap();
    assert!(error.contains("upstream request failed"), "{error}");
    assert!(!error.contains(&addr.to_string()), "{error}");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

impl Setup {
    fn root_url(&self) -> String {
        match self
            .minter
            .presign_put(Uuid::nil(), &"a".repeat(64), Duration::from_secs(1))
        {
            Ok(p) => {
                let rest = p.url.split_once("://").unwrap().1;
                format!("http://{}", &rest[..rest.find('/').unwrap()])
            }
            Err(e) => panic!("{e}"),
        }
    }
}

/// `ANASTRO_TEST_GARAGE="<s3 endpoint> <admin endpoint> <admin token>"`: a
/// fresh Garage, with no layout, bucket or key, which the gateway sets up.
#[tokio::test]
async fn a_real_garage_passes_the_storage_checks() {
    let Ok(env) = std::env::var("ANASTRO_TEST_GARAGE") else {
        eprintln!("ANASTRO_TEST_GARAGE unset: skipped (`just garage-test`)");
        return;
    };
    let [s3, admin, token] = env.split_whitespace().collect::<Vec<_>>()[..] else {
        panic!("ANASTRO_TEST_GARAGE is \"<s3 endpoint> <admin endpoint> <admin token>\"");
    };
    let _ = rustls::crypto::ring::default_provider().install_default();
    let dir = std::env::temp_dir().join(format!("anastro-garage-{}", Uuid::now_v7()));
    let secrets = dir.join("secrets");
    let gateway_key = "a gateway key of at least 32 bytes";
    for (name, value) in [
        ("gateway_key", gateway_key.to_owned()),
        (
            "garage_access_key_id",
            format!("GK{}", &Uuid::now_v7().simple().to_string()[..24]),
        ),
        ("garage_secret_access_key", "0".repeat(64)),
        ("garage_admin_token", token.to_owned()),
    ] {
        std::fs::create_dir_all(secrets.join("storage/workspaces")).unwrap();
        std::fs::write(secrets.join("storage/workspaces").join(name), value).unwrap();
    }
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let args = anastro_objects::Args {
        store: "workspaces".into(),
        socket: std::path::PathBuf::from(format!("/tmp/agw-{}.sock", std::process::id())),
        nodes: None,
        listen: Some(addr),
        secrets,
        garage: s3.into(),
        spool: dir.join("spool"),
        max_pack_put: 1 << 20,
        max_snapshot_put: 1 << 20,
        max_other_body: 1 << 20,
        body_budget: 4 << 20,
        connections: 16,
        requests: 16,
        header_timeout_secs: 5,
        body_idle_secs: 15,
        request_timeout_secs: 120,
        upstream_timeout_secs: 30,
        response_idle_secs: 15,
        write_timeout_secs: 15,
        layout: anastro_objects::LayoutArgs {
            garage_admin: admin.into(),
            zone: Some("dc1".into()),
            node: "test".into(),
            capacity: "1G".into(),
            data_dir: dir.clone(),
            peers: Vec::new(),
            rpc_port: 3901,
            admin_port: 3903,
        },
    };
    tokio::spawn(async move {
        if let Err(e) = anastro_objects::run(args).await {
            panic!("the gateway: {e:#}");
        }
    });
    let key = GatewayKey::new(gateway_key.as_bytes());
    let root =
        Root::garage("workspaces", &garage_store(), &key).with_gateway(&format!("http://{addr}"));
    let minter = Minter::garage(root.clone(), key).unwrap();
    // The gateway lays Garage out and makes the bucket and key on its own.
    let mut checks = Vec::new();
    for _ in 0..60 {
        checks = anastro_objstore::test_store(&root, Some(&minter)).await;
        if checks.iter().all(|c| c.ok) {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    for c in &checks {
        eprintln!(
            "{} {}: {:?}",
            if c.ok { "ok  " } else { "FAIL" },
            c.name,
            c.detail
        );
    }
    assert!(checks.iter().all(|c| c.ok), "{checks:#?}");
    assert!(checks.len() > 8, "{checks:#?}");

    // A pack's URL with another pack's bytes.
    let org = Uuid::now_v7();
    let put = minter
        .presign_put(org, &"0".repeat(64), Duration::from_secs(60))
        .unwrap();
    let mut req = reqwest::Client::new().put(&put.url).body("not that pack");
    for (k, v) in &put.headers {
        req = req.header(k, v);
    }
    assert_eq!(req.send().await.unwrap().status(), 400);
    std::fs::remove_dir_all(dir).ok();
}
