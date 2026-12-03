use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anastro_config::Store;
use anastro_objstore::object_store::path::Path as Key;
use anastro_objstore::{
    Minter, ObjectStoreExt, Root, TempCredentials, migrate, pack_key, put_presigned, reachable,
    reader, test_store,
};
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use bytes::Bytes;
use time::OffsetDateTime;
use uuid::Uuid;

fn store(toml: &str) -> Store {
    toml::from_str(toml).unwrap()
}

fn local(dir: &Path, name: &str) -> Root {
    let toml = format!(
        "provider = \"local\"\npath = \"{}\"",
        dir.join(name).display()
    );
    Root::load(name, &store(&toml), dir).unwrap()
}

fn secrets(dir: &Path) {
    for (path, value) in [
        ("s/key", "AKIDROOT"),
        ("s/secret", "root-secret"),
        ("s/token", "cf-token"),
    ] {
        let file = dir.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, format!("{value}\n")).unwrap();
    }
}

fn tempdir() -> std::path::PathBuf {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let dir = std::env::temp_dir().join(format!("objstore-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn local_store_passes_its_checks_and_migrates() {
    let dir = tempdir();
    let root = local(&dir, "workspaces");
    let minter = Minter::new(root.clone(), &dir).unwrap();
    let checks = test_store(&root, Some(&minter)).await;
    for c in &checks {
        assert!(c.ok, "{}: {:?}", c.name, c.detail);
    }
    let names: Vec<_> = checks.iter().map(|c| c.name.as_str()).collect();
    assert!(
        names.contains(&"presigned put can't overwrite"),
        "{names:?}"
    );
    assert!(names.contains(&"read with them"), "{names:?}");

    // A pack through a presigned PUT, read with the org's credentials.
    let org = Uuid::now_v7();
    let pack = Bytes::from_static(b"a pack");
    let id = blake3::hash(&pack).to_hex().to_string();
    let put = minter
        .presign_put(org, &id, Duration::from_secs(60))
        .unwrap();
    assert!(put.url.starts_with("file://"), "{}", put.url);
    put_presigned(&reqwest::Client::new(), &put, pack.clone())
        .await
        .unwrap();
    assert!(
        minter
            .presign_put(org, "not-a-pack", Duration::from_secs(60))
            .is_err()
    );
    let creds = minter
        .mint(org, OffsetDateTime::now_utc() + Duration::from_secs(30))
        .await
        .unwrap();
    let TempCredentials::Local { prefix, .. } = &creds else {
        panic!("{creds:?}")
    };
    assert_eq!(prefix, &format!("o/{org}/"));
    let runner = reader(&creds).unwrap();
    let key = Key::from(format!("packs/{id}"));
    assert_eq!(runner.get(&key).await.unwrap().bytes().await.unwrap(), pack);
    assert!(runner.delete(&key).await.is_err());
    assert!(
        runner
            .put(&Key::from("packs/x"), Bytes::from_static(b"x").into())
            .await
            .is_err()
    );

    // Everything moves to another store, verified; again, nothing to copy.
    let other = local(&dir, "elsewhere");
    let done = migrate(&root, &other).await.unwrap();
    assert_eq!((done.copied, done.present), (1, 0));
    let copied = other.object_store().unwrap();
    assert_eq!(
        copied
            .get(&Key::from(pack_key(org, &id)))
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap(),
        pack
    );
    let again = migrate(&root, &other).await.unwrap();
    assert_eq!((again.copied, again.present), (0, 1));

    // A pack whose contents don't match its ID isn't copied.
    let bad = format!("o/{org}/packs/{}", "0".repeat(64));
    root.object_store()
        .unwrap()
        .put(&Key::from(bad), Bytes::from_static(b"nope").into())
        .await
        .unwrap();
    let err = migrate(&root, &other).await.unwrap_err();
    assert!(err.to_string().contains("pack ID"), "{err}");

    // A read-only store refuses writes.
    let mut ro = store(&format!(
        "provider = \"local\"\npath = \"{}\"\nread_only = true",
        dir.join("workspaces").display()
    ));
    ro.read_only = true;
    let ro = Root::load("workspaces", &ro, &dir).unwrap();
    assert!(
        ro.object_store()
            .unwrap()
            .put(&Key::from("x"), Bytes::from_static(b"x").into())
            .await
            .is_err()
    );
    assert!(migrate(&other, &ro).await.is_err());
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn a_store_is_reachable_when_it_answers_a_head_found_or_not() {
    let dir = tempdir();
    secrets(&dir);
    let within = Duration::from_secs(5);
    reachable(&local(&dir, "backups"), within).await.unwrap();

    // One HEAD of the probe key: a 404 is an answer, a 403 isn't.
    let heads = Seen::default();
    let s3 = serve(
        axum::Router::new()
            .route(
                "/{*key}",
                axum::routing::head(
                    |State(seen): State<Seen>, headers: HeaderMap, uri: axum::http::Uri| async move {
                        let path = uri.path().to_owned();
                        let refused = path.starts_with("/refused/");
                        seen.0.lock().unwrap().push((headers, path));
                        if refused {
                            axum::http::StatusCode::FORBIDDEN
                        } else {
                            axum::http::StatusCode::NOT_FOUND
                        }
                    },
                ),
            )
            .with_state(heads.clone()),
    )
    .await;
    let s3_store = |bucket: &str, endpoint: &str| {
        let cfg = store(&format!(
            r#"
            provider = "s3"
            endpoint = "{endpoint}"
            bucket = "{bucket}"
            prefix = "pg/"
            access_key_id = "secret:s/key"
            secret_access_key = "secret:s/secret"
            "#
        ));
        Root::load("backups", &cfg, &dir).unwrap()
    };
    reachable(&s3_store("backups", &s3), within).await.unwrap();
    {
        let seen = heads.0.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].1, "/backups/pg/_anastro-probe/reachable");
        assert!(seen[0].0.contains_key("authorization"));
    }
    let err = reachable(&s3_store("refused", &s3), within)
        .await
        .unwrap_err();
    assert!(format!("{err:#}").contains("403"), "{err:#}");

    // Nothing listening: no answer in time.
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = closed.local_addr().unwrap();
    drop(closed);
    let err = reachable(
        &s3_store("backups", &format!("http://{addr}")),
        Duration::from_secs(1),
    )
    .await
    .unwrap_err();
    assert!(!format!("{err:#}").is_empty());
    std::fs::remove_dir_all(&dir).ok();
}

#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<(HeaderMap, String)>>>);

async fn serve(app: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    format!("http://{addr}")
}

#[tokio::test]
async fn garage_page_store_uses_one_bounded_request_per_page() {
    type ListQueries = Arc<Mutex<Vec<HashMap<String, String>>>>;

    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let queries: ListQueries = Arc::new(Mutex::new(Vec::new()));
    let api = serve(
        axum::Router::new()
            .route(
                "/{*path}",
                get(
                    |State(queries): State<ListQueries>,
                     Query(query): Query<HashMap<String, String>>| async move {
                        queries.lock().unwrap().push(query.clone());
                        let (key, continuation) = if query.contains_key("continuation-token") {
                            ("tenant/o/b", "")
                        } else {
                            (
                                "tenant/o/a",
                                "<NextContinuationToken>next</NextContinuationToken>",
                            )
                        };
                        (
                            [("content-type", "application/xml")],
                            format!(
                                "<ListBucketResult><Contents><Key>{key}</Key><Size>1</Size>\
                                 <LastModified>2026-01-01T00:00:00Z</LastModified><ETag>x</ETag>\
                                 </Contents>{continuation}</ListBucketResult>"
                            ),
                        )
                    },
                ),
            )
            .with_state(queries.clone()),
    )
    .await;
    let cfg = store(
        r#"
        provider = "garage"
        prefix = "tenant/"
        "#,
    );
    let root = Root::garage(
        "workspaces",
        &cfg,
        &anastro_objstore::garage::GatewayKey::new(b"0123456789abcdef0123456789abcdef"),
    )
    .with_gateway(&api);
    let (_, pages) = root.object_store_with_pages().unwrap();
    let pages = pages.unwrap();

    let first = pages.list_page("o/", None, 2).await.unwrap();
    assert_eq!(first.objects[0].location.as_ref(), "o/a");
    assert_eq!(first.continuation.as_deref(), Some("next"));
    let second = pages.list_page("o/", first.continuation, 2).await.unwrap();
    assert_eq!(second.objects[0].location.as_ref(), "o/b");
    assert_eq!(second.continuation, None);

    let queries = queries.lock().unwrap();
    assert_eq!(queries.len(), 2);
    for query in queries.iter() {
        assert_eq!(query.get("list-type").map(String::as_str), Some("2"));
        assert_eq!(query.get("prefix").map(String::as_str), Some("tenant/o/"));
        assert_eq!(query.get("max-keys").map(String::as_str), Some("2"));
    }
    assert!(!queries[0].contains_key("continuation-token"));
    assert_eq!(
        queries[1].get("continuation-token").map(String::as_str),
        Some("next")
    );
}

#[tokio::test]
async fn r2_credentials_come_from_cloudflare_scoped_to_the_org() {
    let dir = tempdir();
    secrets(&dir);
    let seen = Seen::default();
    let api = serve(
        axum::Router::new()
            .route(
                "/accounts/acct/r2/temp-access-credentials",
                post(
                    |State(seen): State<Seen>, headers: HeaderMap, body: String| async move {
                        seen.0.lock().unwrap().push((headers, body));
                        axum::Json(serde_json::json!({
                            "success": true,
                            "errors": [],
                            "result": {
                                "accessKeyId": "TEMPKEY",
                                "secretAccessKey": "temp-secret",
                                "sessionToken": "temp-token",
                            },
                        }))
                    },
                ),
            )
            .with_state(seen.clone()),
    )
    .await;
    let cfg = store(
        r#"
        provider = "r2"
        account_id = "acct"
        bucket = "ws"
        prefix = "dwfs/"
        access_key_id = "secret:s/key"
        secret_access_key = "secret:s/secret"
        temp_credentials = { api_token = "secret:s/token", max_ttl = "10m" }
        "#,
    );
    let minter = Minter::new(Root::load("workspaces", &cfg, &dir).unwrap(), &dir)
        .unwrap()
        .with_cloudflare_api(&api);
    let org = Uuid::now_v7();
    let creds = minter
        .mint(org, OffsetDateTime::now_utc() + Duration::from_secs(3600))
        .await
        .unwrap();
    let TempCredentials::S3 {
        endpoint,
        bucket,
        prefix,
        access_key_id,
        session_token,
        expires_at,
        ..
    } = &creds
    else {
        panic!("{creds:?}")
    };
    assert_eq!(endpoint, "https://acct.r2.cloudflarestorage.com");
    assert_eq!(bucket, "ws");
    assert_eq!(prefix, &format!("dwfs/o/{org}/"));
    assert_eq!(access_key_id, "TEMPKEY");
    assert_eq!(session_token.as_deref(), Some("temp-token"));
    // Capped by max_ttl.
    assert!(*expires_at <= OffsetDateTime::now_utc() + Duration::from_secs(601));

    let (headers, body) = seen.0.lock().unwrap()[0].clone();
    assert_eq!(headers["authorization"], "Bearer cf-token");
    let body: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["bucket"], "ws");
    assert_eq!(body["parentAccessKeyId"], "AKIDROOT");
    assert_eq!(body["permission"], "object-read-only");
    assert_eq!(
        body["prefixes"],
        serde_json::json!([format!("dwfs/o/{org}/")])
    );
    assert_eq!(body["ttlSeconds"], 600);

    // A pack's URL is for its key alone, and must be sent If-None-Match.
    let id = "ab".repeat(32);
    let put = minter
        .presign_put(org, &id, Duration::from_secs(300))
        .unwrap();
    assert!(
        put.url.starts_with(&format!(
            "https://acct.r2.cloudflarestorage.com/ws/dwfs/o/{org}/packs/{id}?"
        )),
        "{}",
        put.url
    );
    assert!(
        put.url.contains("X-Amz-SignedHeaders=host%3Bif-none-match"),
        "{}",
        put.url
    );
    assert!(put.url.contains("X-Amz-Expires=300"), "{}", put.url);
    assert_eq!(put.headers["if-none-match"], "*");
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn s3_credentials_come_from_sts_with_a_session_policy() {
    let dir = tempdir();
    secrets(&dir);
    let seen = Seen::default();
    let sts = serve(
        axum::Router::new()
            .route(
                "/",
                post(
                    |State(seen): State<Seen>, headers: HeaderMap, body: String| async move {
                        seen.0.lock().unwrap().push((headers, body));
                        "<AssumeRoleResponse><AssumeRoleResult><Credentials>\
                         <AccessKeyId>ASIATEMP</AccessKeyId>\
                         <SecretAccessKey>sts-secret</SecretAccessKey>\
                         <SessionToken>sts-token</SessionToken>\
                         <Expiration>2030-01-01T00:00:00Z</Expiration>\
                         </Credentials></AssumeRoleResult></AssumeRoleResponse>"
                    },
                ),
            )
            .with_state(seen.clone()),
    )
    .await;
    let cfg = store(&format!(
        r#"
        provider = "s3"
        endpoint = "{sts}"
        bucket = "ws"
        path_style = false
        access_key_id = "secret:s/key"
        secret_access_key = "secret:s/secret"
        sts_role_arn = "arn:aws:iam::123:role/runners"
        "#
    ));
    let minter = Minter::new(Root::load("workspaces", &cfg, &dir).unwrap(), &dir).unwrap();
    let org = Uuid::now_v7();
    let wanted = OffsetDateTime::now_utc() + Duration::from_secs(75);
    let creds = minter.mint(org, wanted).await.unwrap();
    let TempCredentials::S3 {
        access_key_id,
        session_token,
        path_style,
        expires_at,
        ..
    } = &creds
    else {
        panic!("{creds:?}")
    };
    assert_eq!(access_key_id, "ASIATEMP");
    assert_eq!(session_token.as_deref(), Some("sts-token"));
    assert!(!path_style);
    assert!(*expires_at <= wanted);

    let (headers, body) = seen.0.lock().unwrap()[0].clone();
    let auth = headers["authorization"].to_str().unwrap();
    assert!(
        auth.starts_with("AWS4-HMAC-SHA256 Credential=AKIDROOT/"),
        "{auth}"
    );
    assert!(auth.contains("/us-east-1/sts/aws4_request"), "{auth}");
    let form: std::collections::HashMap<String, String> = body
        .split('&')
        .map(|kv| {
            let (k, v) = kv.split_once('=').unwrap();
            (k.to_owned(), percent_decode(v))
        })
        .collect();
    assert_eq!(form["Action"], "AssumeRole");
    assert_eq!(form["RoleArn"], "arn:aws:iam::123:role/runners");
    // STS's minimum, though the lease wanted 75 s.
    assert_eq!(form["DurationSeconds"], "900");
    let policy: serde_json::Value = serde_json::from_str(&form["Policy"]).unwrap();
    assert_eq!(
        policy["Statement"][0]["Resource"][0],
        format!("arn:aws:s3:::ws/o/{org}/*")
    );
    assert_eq!(policy["Statement"][0]["Action"][0], "s3:GetObject");
    let object_deadline = &policy["Statement"][0]["Condition"]["DateLessThan"]["aws:CurrentTime"];
    let list_deadline = &policy["Statement"][1]["Condition"]["DateLessThan"]["aws:CurrentTime"];
    assert_eq!(object_deadline, list_deadline);
    let policy_deadline = OffsetDateTime::parse(
        object_deadline.as_str().unwrap(),
        &time::format_description::well_known::Rfc3339,
    )
    .unwrap();
    assert!(policy_deadline <= wanted);

    // Virtual-hosted: the bucket is in the host name.
    let put = minter
        .presign_put(org, &"cd".repeat(32), Duration::from_secs(60))
        .unwrap();
    let host = sts.strip_prefix("http://").unwrap();
    assert!(
        put.url
            .starts_with(&format!("http://ws.{host}/o/{org}/packs/")),
        "{}",
        put.url
    );
    std::fs::remove_dir_all(&dir).ok();
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap());
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

/// A real S3-compatible store, when `ANASTRO_TEST_S3` names one as
/// `<endpoint> <bucket> <access key> <secret key>` (`just s3-test` starts
/// RustFS in Docker for it): every check `anastroctl cluster storage test` runs,
/// with runners' credentials from its STS.
#[tokio::test]
async fn a_real_s3_store_passes_its_checks() {
    let Ok(spec) = std::env::var("ANASTRO_TEST_S3") else {
        eprintln!("ANASTRO_TEST_S3 isn't set; skipping");
        return;
    };
    let [endpoint, bucket, key, secret] = spec.split_whitespace().collect::<Vec<_>>()[..] else {
        panic!("ANASTRO_TEST_S3: <endpoint> <bucket> <access key> <secret key>");
    };
    let dir = tempdir();
    for (path, value) in [("s/key", key), ("s/secret", secret)] {
        let file = dir.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, value).unwrap();
    }
    let cfg = store(&format!(
        r#"
        provider = "s3"
        endpoint = "{endpoint}"
        bucket = "{bucket}"
        prefix = "test-{}/"
        access_key_id = "secret:s/key"
        secret_access_key = "secret:s/secret"
        sts_role_arn = "arn:aws:iam::000000000000:role/runners"
        "#,
        Uuid::now_v7()
    ));
    let root = Root::load("workspaces", &cfg, &dir).unwrap();
    let minter = Minter::new(root.clone(), &dir).unwrap();
    let checks = test_store(&root, Some(&minter)).await;
    for c in &checks {
        assert!(c.ok, "{}: {:?}", c.name, c.detail);
    }
}
