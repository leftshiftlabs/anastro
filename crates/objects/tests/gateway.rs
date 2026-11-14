//! The gateway in front of a stand-in Garage that checks the gateway's own
//! signature and keeps objects in memory, and, with `ANASTRO_TEST_GARAGE`
//! (`just garage-test`), in front of a real one.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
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
struct GarageState {
    objects: Mutex<HashMap<String, Bytes>>,
    gate_first_put: Mutex<Option<Arc<PutGate>>>,
    fail_next_put: AtomicBool,
    gets: AtomicUsize,
    puts: AtomicUsize,
}

#[derive(Default)]
struct PutGate {
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

type Objects = Arc<GarageState>;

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
            let objects = objects.objects.lock().unwrap();
            let mut keys: Vec<_> = objects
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
    let body = if parts.method == "PUT" || parts.method == "POST" {
        axum::body::to_bytes(body, usize::MAX).await.unwrap()
    } else {
        Bytes::new()
    };
    match parts.method.as_str() {
        "PUT" => {
            let put = objects.puts.fetch_add(1, Ordering::SeqCst);
            let gate = objects.gate_first_put.lock().unwrap().clone();
            if put == 0
                && let Some(gate) = gate
            {
                gate.entered.notify_one();
                gate.release.notified().await;
            }
            if objects.fail_next_put.swap(false, Ordering::SeqCst) {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
            let tag = etag(&body);
            objects.objects.lock().unwrap().insert(key, body);
            [("etag", tag)].into_response()
        }
        "GET" | "HEAD" => {
            objects.gets.fetch_add(1, Ordering::SeqCst);
            let objects = objects.objects.lock().unwrap();
            match objects.get(&key) {
                Some(b) if parts.method == "GET" => {
                    ([("etag", etag(b))], b.clone()).into_response()
                }
                Some(b) => [
                    ("etag", etag(b)),
                    ("content-length", b.len().to_string()),
                    ("last-modified", "Wed, 21 Oct 2015 07:28:00 GMT".into()),
                ]
                .into_response(),
                None => StatusCode::NOT_FOUND.into_response(),
            }
        }
        "DELETE" => {
            objects.objects.lock().unwrap().remove(&key);
            (StatusCode::NO_CONTENT, [("content-length", "0")]).into_response()
        }
        "POST" if parts.uri.query() == Some("delete=") => {
            let body = String::from_utf8_lossy(&body);
            let key = body
                .split_once("<Key>")
                .and_then(|(_, rest)| rest.split_once("</Key>"))
                .map_or("", |(key, _)| key);
            objects
                .objects
                .lock()
                .unwrap()
                .remove(&format!("/anastro-workspaces/{key}"));
            (
                StatusCode::OK,
                [("content-type", "application/xml")],
                format!(
                    "<DeleteResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Deleted><Key>{key}</Key></Deleted></DeleteResult>"
                ),
            )
                .into_response()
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
    key: GatewayKey,
    pool: anastro_db::PgPool,
}

async fn setup(pool: anastro_db::PgPool) -> Setup {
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
                generation: 0,
            },
            pool.clone().into(),
            Limits {
                max_pack_put: 1 << 20,
                max_snapshot_put: 1 << 20,
                ..Limits::default()
            },
            spool.path().to_owned(),
            Duration::from_secs(5),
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
        key,
        pool,
    }
}

async fn gateway(s: &Setup, timeout: Duration) -> Minter {
    let gateway = Arc::new(
        Gateway::new(
            "workspaces",
            s.key.clone(),
            Upstream {
                endpoint: s.upstream.clone(),
                access_key_id: GARAGE_KEY.into(),
                secret_access_key: GARAGE_SECRET.into(),
                generation: 0,
            },
            s.pool.clone().into(),
            Limits {
                max_pack_put: 1 << 20,
                max_snapshot_put: 1 << 20,
                ..Limits::default()
            },
            s._spool.path().to_owned(),
            timeout,
        )
        .unwrap(),
    );
    let url = serve(gateway.router()).await;
    let root = Root::garage("workspaces", &garage_store(), &s.key).with_gateway(&url);
    Minter::garage(root, s.key.clone()).unwrap()
}

async fn put(
    http: &reqwest::Client,
    put: &anastro_objstore::PresignedPut,
    body: Bytes,
) -> reqwest::Response {
    let mut request = http.put(&put.url).body(body);
    for (name, value) in &put.headers {
        request = request.header(name, value);
    }
    request.send().await.unwrap()
}

fn snapshot_path(org: Uuid, id: &str) -> String {
    format!("o/{org}/snap/{id}")
}

fn stored(objects: &Objects, key: &str) -> Option<Bytes> {
    objects
        .objects
        .lock()
        .unwrap()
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

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn root_credentials_reach_garage_with_its_own_key(pool: anastro_db::PgPool) {
    let s = setup(pool).await;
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

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn readiness_round_trip_removes_its_probe(pool: anastro_db::PgPool) {
    let s = setup(pool).await;
    anastro_objstore::readiness_probe(&s.root, "storage-1")
        .await
        .unwrap();
    assert!(
        s.objects
            .objects
            .lock()
            .unwrap()
            .keys()
            .all(|key| !key.contains("_anastro-readiness"))
    );
}

#[tokio::test]
async fn previous_gateway_credential_stops_at_its_deadline() {
    async fn rotated(until: OffsetDateTime) -> Root {
        let objects = Objects::default();
        let upstream = serve(axum::Router::new().fallback(garage).with_state(objects)).await;
        let old = GatewayKey::new(b"the old gateway key is at least 32 bytes");
        let current = GatewayKey::new(b"the new gateway key is at least 32 bytes");
        let gateway = Arc::new(
            Gateway::new(
                "workspaces",
                current,
                Upstream {
                    endpoint: upstream,
                    access_key_id: GARAGE_KEY.into(),
                    secret_access_key: GARAGE_SECRET.into(),
                    generation: 2,
                },
                sqlx::postgres::PgPoolOptions::new()
                    .connect_lazy("postgres://localhost/anastro")
                    .unwrap()
                    .into(),
                Limits::default(),
                tempfile::tempdir().unwrap().keep(),
                Duration::from_secs(5),
            )
            .unwrap()
            .with_previous_key(old.clone(), until),
        );
        let url = serve(gateway.router()).await;
        Root::garage("workspaces", &garage_store(), &old).with_gateway(&url)
    }

    let live = rotated(OffsetDateTime::now_utc() + Duration::from_secs(60)).await;
    assert!(
        live.object_store()
            .unwrap()
            .put(&Path::from("old-live"), Bytes::new().into())
            .await
            .is_ok()
    );
    let expired = rotated(OffsetDateTime::now_utc() - Duration::from_secs(1)).await;
    assert!(
        expired
            .object_store()
            .unwrap()
            .put(&Path::from("old-expired"), Bytes::new().into())
            .await
            .is_err()
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn readers_read_their_org_only(pool: anastro_db::PgPool) {
    let s = setup(pool).await;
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

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn presigned_puts_store_a_matching_pack_once(pool: anastro_db::PgPool) {
    let s = setup(pool).await;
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

    // An identical retry is idempotent; other bytes don't pass the pack hash.
    for (body, status) in [(pack.clone(), 200), (Bytes::from_static(b"other"), 400)] {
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

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn presigned_puts_authenticate_snapshot_identity(pool: anastro_db::PgPool) {
    let s = setup(pool).await;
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
    let restarted = Arc::new(
        Gateway::new(
            "workspaces",
            s.key.clone(),
            Upstream {
                endpoint: s.upstream.clone(),
                access_key_id: GARAGE_KEY.into(),
                secret_access_key: GARAGE_SECRET.into(),
                generation: 0,
            },
            s.pool.clone().into(),
            Limits {
                max_pack_put: 1 << 20,
                max_snapshot_put: 1 << 20,
                ..Limits::default()
            },
            s._spool.path().to_owned(),
            Duration::from_secs(5),
        )
        .unwrap(),
    );
    let restarted_url = serve(restarted.router()).await;
    let restarted_root =
        Root::garage("workspaces", &garage_store(), &s.key).with_gateway(&restarted_url);
    let restarted_minter = Minter::garage(restarted_root, s.key.clone()).unwrap();
    let restarted_put = restarted_minter
        .presign_object(&snapshot_key(org, &id), Duration::from_secs(60))
        .unwrap();
    let mut restarted_retry = http.put(&restarted_put.url).body(bytes.clone());
    for (k, v) in &restarted_put.headers {
        restarted_retry = restarted_retry.header(k, v);
    }
    assert_eq!(
        restarted_retry.send().await.unwrap().status(),
        StatusCode::OK
    );

    let mut retry = http.put(&put.url).body(bytes.clone());
    for (k, v) in &put.headers {
        retry = retry.header(k, v);
    }
    assert_eq!(retry.send().await.unwrap().status(), StatusCode::OK);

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

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn two_gateways_cannot_publish_conflicting_snapshot_bytes(pool: anastro_db::PgPool) {
    let s = setup(pool).await;
    let other = gateway(&s, Duration::from_secs(5)).await;
    let minters = [&s.minter, &other];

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
    assert_eq!(stored(&s.objects, &key), Some(valid));
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn independent_gateways_serialize_the_old_absence_upload_race(pool: anastro_db::PgPool) {
    let s = setup(pool).await;
    let other = gateway(&s, Duration::from_secs(5)).await;
    let gate = Arc::new(PutGate::default());
    *s.objects.gate_first_put.lock().unwrap() = Some(gate.clone());
    let org = Uuid::now_v7();
    let key = snapshot_path(org, &"a".repeat(64));
    let first_put = s
        .minter
        .presign_object(&key, Duration::from_secs(60))
        .unwrap();
    let second_put = other.presign_object(&key, Duration::from_secs(60)).unwrap();
    let http = reqwest::Client::new();

    // Stop the first request after its absence check and before Garage mutates
    // the object. The old HEAD-then-PUT protocol let the second gateway reach
    // this same point and both PUTs ran. The database row lock keeps it out.
    let first = tokio::spawn({
        let http = http.clone();
        async move { put(&http, &first_put, Bytes::from_static(b"first")).await }
    });
    tokio::time::timeout(Duration::from_secs(2), gate.entered.notified())
        .await
        .unwrap();
    let second = tokio::spawn({
        let http = http.clone();
        async move { put(&http, &second_put, Bytes::from_static(b"second")).await }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(s.objects.puts.load(Ordering::SeqCst), 1);
    assert!(!second.is_finished());
    gate.release.notify_one();

    assert_eq!(first.await.unwrap().status(), StatusCode::OK);
    let conflict = second.await.unwrap();
    assert_eq!(conflict.status(), StatusCode::PRECONDITION_FAILED);
    assert!(conflict.text().await.unwrap().contains("different bytes"));
    assert_eq!(stored(&s.objects, &key).as_deref(), Some(&b"first"[..]));
    assert_eq!(s.objects.puts.load(Ordering::SeqCst), 1);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn identical_cross_gateway_race_is_idempotent(pool: anastro_db::PgPool) {
    let s = setup(pool).await;
    let other = gateway(&s, Duration::from_secs(5)).await;
    let gate = Arc::new(PutGate::default());
    *s.objects.gate_first_put.lock().unwrap() = Some(gate.clone());
    let org = Uuid::now_v7();
    let key = snapshot_path(org, &"b".repeat(64));
    let one = s
        .minter
        .presign_object(&key, Duration::from_secs(60))
        .unwrap();
    let two = other.presign_object(&key, Duration::from_secs(60)).unwrap();
    let http = reqwest::Client::new();
    let first = tokio::spawn({
        let http = http.clone();
        async move { put(&http, &one, Bytes::from_static(b"same")).await }
    });
    tokio::time::timeout(Duration::from_secs(2), gate.entered.notified())
        .await
        .unwrap();
    let second = tokio::spawn({
        let http = http.clone();
        async move { put(&http, &two, Bytes::from_static(b"same")).await }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(s.objects.puts.load(Ordering::SeqCst), 1);
    gate.release.notify_one();
    assert_eq!(first.await.unwrap().status(), StatusCode::OK);
    assert_eq!(second.await.unwrap().status(), StatusCode::OK);
    assert_eq!(stored(&s.objects, &key).as_deref(), Some(&b"same"[..]));
    assert_eq!(s.objects.puts.load(Ordering::SeqCst), 1);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn pending_reservations_recover_before_and_after_upload_and_restart(
    pool: anastro_db::PgPool,
) {
    let s = setup(pool.clone()).await;
    let org = Uuid::now_v7();
    let before = snapshot_path(org, &"c".repeat(64));
    let bytes = Bytes::from_static(b"reserved bytes");
    sqlx::query(
        "insert into objects.garage_put_once \
         (store, object_key, digest, size, committed_at) values ($1,$2,$3,$4,null)",
    )
    .bind("workspaces")
    .bind(&before)
    .bind(blake3::hash(&bytes).as_bytes().as_slice())
    .bind(i64::try_from(bytes.len()).unwrap())
    .execute(&pool)
    .await
    .unwrap();
    let restarted = gateway(&s, Duration::from_secs(5)).await;
    let request = restarted
        .presign_object(&before, Duration::from_secs(60))
        .unwrap();
    assert_eq!(
        put(&reqwest::Client::new(), &request, bytes.clone())
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(stored(&s.objects, &before), Some(bytes.clone()));

    // Garage accepted the second object, then the gateway died before it
    // marked the reservation committed. A new process adopts the exact bytes.
    let after = snapshot_path(org, &"d".repeat(64));
    sqlx::query(
        "insert into objects.garage_put_once \
         (store, object_key, digest, size, committed_at) values ($1,$2,$3,$4,null)",
    )
    .bind("workspaces")
    .bind(&after)
    .bind(blake3::hash(&bytes).as_bytes().as_slice())
    .bind(i64::try_from(bytes.len()).unwrap())
    .execute(&pool)
    .await
    .unwrap();
    s.objects
        .objects
        .lock()
        .unwrap()
        .insert(format!("/anastro-workspaces/{after}"), bytes.clone());
    let restarted = gateway(&s, Duration::from_secs(5)).await;
    let same = restarted
        .presign_object(&after, Duration::from_secs(60))
        .unwrap();
    assert_eq!(
        put(&reqwest::Client::new(), &same, bytes.clone())
            .await
            .status(),
        StatusCode::OK
    );
    let committed: bool = sqlx::query_scalar(
        "select committed_at is not null from objects.garage_put_once \
         where store='workspaces' and object_key=$1",
    )
    .bind(&after)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(committed);
    let conflict = put(
        &reqwest::Client::new(),
        &same,
        Bytes::from_static(b"different"),
    )
    .await;
    assert_eq!(conflict.status(), StatusCode::PRECONDITION_FAILED);
    assert_eq!(stored(&s.objects, &after), Some(bytes));
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn failed_upload_keeps_a_recoverable_fail_closed_reservation(pool: anastro_db::PgPool) {
    let s = setup(pool).await;
    s.objects.fail_next_put.store(true, Ordering::SeqCst);
    let org = Uuid::now_v7();
    let key = snapshot_path(org, &"e".repeat(64));
    let request = s
        .minter
        .presign_object(&key, Duration::from_secs(60))
        .unwrap();
    let http = reqwest::Client::new();
    assert_eq!(
        put(&http, &request, Bytes::from_static(b"retry me"))
            .await
            .status(),
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert!(stored(&s.objects, &key).is_none());
    assert_eq!(
        put(&http, &request, Bytes::from_static(b"conflict"))
            .await
            .status(),
        StatusCode::PRECONDITION_FAILED
    );
    assert_eq!(
        put(&http, &request, Bytes::from_static(b"retry me"))
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(stored(&s.objects, &key).as_deref(), Some(&b"retry me"[..]));
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn timed_out_upload_releases_its_lock_but_not_its_digest(pool: anastro_db::PgPool) {
    let s = setup(pool).await;
    let short = gateway(&s, Duration::from_millis(50)).await;
    let gate = Arc::new(PutGate::default());
    *s.objects.gate_first_put.lock().unwrap() = Some(gate.clone());
    let org = Uuid::now_v7();
    let key = snapshot_path(org, &"f".repeat(64));
    let request = short.presign_object(&key, Duration::from_secs(60)).unwrap();
    let http = reqwest::Client::new();
    let stalled = tokio::spawn({
        let http = http.clone();
        let request = request.clone();
        async move { put(&http, &request, Bytes::from_static(b"timed out")).await }
    });
    tokio::time::timeout(Duration::from_secs(2), gate.entered.notified())
        .await
        .unwrap();
    assert_eq!(stalled.await.unwrap().status(), StatusCode::BAD_GATEWAY);
    gate.release.notify_one();

    let restarted = gateway(&s, Duration::from_secs(5)).await;
    let request = restarted
        .presign_object(&key, Duration::from_secs(60))
        .unwrap();
    assert_eq!(
        put(&http, &request, Bytes::from_static(b"different"))
            .await
            .status(),
        StatusCode::PRECONDITION_FAILED
    );
    assert_eq!(
        put(&http, &request, Bytes::from_static(b"timed out"))
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(stored(&s.objects, &key).as_deref(), Some(&b"timed out"[..]));
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn unknown_keys_and_regions_are_refused(pool: anastro_db::PgPool) {
    let s = setup(pool).await;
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

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn signed_redirects_never_leave_the_garage_origin(pool: anastro_db::PgPool) {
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
    let spool = tempfile::tempdir().unwrap();
    let gateway = Arc::new(
        Gateway::new(
            "workspaces",
            key.clone(),
            Upstream {
                endpoint: upstream.clone(),
                access_key_id: GARAGE_KEY.into(),
                secret_access_key: GARAGE_SECRET.into(),
                generation: 0,
            },
            pool.into(),
            Limits {
                max_pack_put: 1 << 20,
                ..Limits::default()
            },
            spool.path().to_owned(),
            Duration::from_secs(5),
        )
        .unwrap(),
    );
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

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn malformed_upstream_header_lines_fail_closed(pool: anastro_db::PgPool) {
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
    let spool = tempfile::tempdir().unwrap();
    let gateway = Arc::new(
        Gateway::new(
            "workspaces",
            key.clone(),
            Upstream {
                endpoint: format!("http://{addr}"),
                access_key_id: GARAGE_KEY.into(),
                secret_access_key: GARAGE_SECRET.into(),
                generation: 0,
            },
            pool.into(),
            Limits {
                max_pack_put: 1 << 20,
                ..Limits::default()
            },
            spool.path().to_owned(),
            Duration::from_secs(5),
        )
        .unwrap(),
    );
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
    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL for the Garage test");
    let db = anastro_db::connect(&database_url, None).await.unwrap();
    assert!(anastro_db::migrate(&db).await.unwrap());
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
        database_url,
        database_password_file: None,
        put_once_timeout_secs: 10,
        org_quota_bytes: 1 << 30,
        layout: anastro_objects::LayoutArgs {
            garage_admin: admin.into(),
            zone: Some("dc1".into()),
            node: "test".into(),
            capacity: "1G".into(),
            data_dir: dir.clone(),
            storage_nodes: dir.join("storage-nodes"),
            admin_socket: dir.join("admin.sock"),
            admin_dial_socket: dir.join("admin-dial.sock"),
            expected_nodes: Vec::new(),
            readiness: dir.join("readiness.json"),
            rpc_port: 3901,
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
