//! `dwfs/1` with a real workspaces store (§12.3): a lease carries read-only
//! credentials for the org's prefix, `PresignPuts` returns URLs a runner
//! uploads an engine snapshot through, and the control plane sees it there.
//! A `local` store always; an S3-compatible one when `ANASTRO_TEST_S3` names
//! it as `<endpoint> <bucket> <access key> <secret key>`.

use std::sync::Arc;

use anastro_api::dwfs::DwfsState;
use anastro_api::dwfs_app;
use anastro_api_types::dwfs::{LeaseMode, TempCredentials};
use anastro_db::{Db, PgPool};
use anastro_dwfs_engine::crypto::{Key32, VolumeKeys};
use anastro_dwfs_engine::model::{Kind, ROOT_INO};
use anastro_dwfs_engine::remote::{
    ObjectKey, PresignedPut, PresignedSink, Presigner, Remote, S3Config,
};
use anastro_dwfs_engine::{Mode, Owner, Volume, VolumeOptions};
use anastro_iroh_transport::{EndpointId, Peer, SecretKey};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use dwfs_control::catalog::{self, LeaseTiming};
use dwfs_control::config::DwfsConfig;
use dwfs_control::token::LeaseSigner;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

async fn call(
    app: &Router,
    method: Method,
    path: &str,
    peer: EndpointId,
    body: Value,
) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    req.extensions_mut().insert(Peer(peer));
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

/// The runner's side of `PresignPuts`.
struct Dwfs1 {
    app: Router,
    runner: EndpointId,
    lease: Uuid,
}

#[async_trait::async_trait]
impl Presigner for Dwfs1 {
    async fn presign(&self, keys: &[ObjectKey]) -> anastro_dwfs_engine::Result<Vec<String>> {
        Ok(self
            .presign_with_headers(keys)
            .await?
            .into_iter()
            .map(|p| p.url)
            .collect())
    }

    async fn presign_with_headers(
        &self,
        keys: &[ObjectKey],
    ) -> anastro_dwfs_engine::Result<Vec<PresignedPut>> {
        let (mut packs, mut snapshots) = (Vec::new(), Vec::new());
        for k in keys {
            match k {
                ObjectKey::Pack(p) => packs.push(p.to_hex()),
                ObjectKey::Snapshot(s) => snapshots.push(s.to_hex()),
            }
        }
        let (status, body) = call(
            &self.app,
            Method::POST,
            &format!("/v1/leases/{}/presign", self.lease),
            self.runner,
            json!({"packs": packs, "snapshots": snapshots}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        Ok(body
            .as_array()
            .unwrap()
            .iter()
            .map(|p| PresignedPut {
                url: p["url"].as_str().unwrap().into(),
                headers: p["headers"]
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(k, v)| (k.clone(), v.as_str().unwrap().into()))
                    .collect(),
            })
            .collect())
    }
}

/// What the runner reads the store with: its lease's credentials.
fn remote(creds: &TempCredentials, org: Uuid) -> Remote {
    let handle = tokio::runtime::Handle::current();
    match creds.endpoint.strip_prefix("file://") {
        Some(dir) => Remote::local(std::path::Path::new(dir), org, handle).unwrap(),
        None => Remote::s3(
            S3Config {
                endpoint: Some(creds.endpoint.clone()),
                region: creds.region.clone(),
                bucket: creds.bucket.clone(),
                prefix: creds
                    .prefix
                    .strip_suffix(&format!("o/{org}/"))
                    .unwrap()
                    .into(),
                path_style: creds.path_style,
                access_key_id: Some(creds.access_key_id.clone()),
                secret_access_key: Some(creds.secret_access_key.clone()),
                session_token: creds.session_token.clone(),
                ..S3Config::default()
            },
            org,
            handle,
        )
        .unwrap(),
    }
}

async fn round_trip(pool: PgPool, store: &str, secrets: &[(&str, &str)]) {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let db = Db::from(pool.clone());
    let dir = tempfile::tempdir().unwrap();
    for (path, value) in secrets {
        let file = dir.path().join("secrets").join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, value).unwrap();
    }
    let cfg: anastro_config::Store =
        toml::from_str(&store.replace("$DIR", &dir.path().display().to_string())).unwrap();
    let dwfs = DwfsConfig {
        store_name: "workspaces".into(),
        store: cfg,
        filesystem: Default::default(),
        history: Default::default(),
    };
    let secrets_dir = dir.path().join("secrets");
    let app = dwfs_app(DwfsState {
        db: db.clone(),
        signer: Some(Arc::new(LeaseSigner::new(SecretKey::generate()))),
        timing: LeaseTiming::default(),
        credentials: Some(dwfs.credentials(&secrets_dir).unwrap()),
        store: Some(dwfs.object_store(&secrets_dir).unwrap()),
        links: None,
    });
    let runner = SecretKey::generate().public();
    let org = Uuid::new_v4();
    sqlx::query("insert into auth.orgs (id, name) values ($1, 'acme')")
        .bind(org)
        .execute(&pool)
        .await
        .unwrap();
    let ws = {
        let mut conn = db.write().await.unwrap();
        let ws = catalog::create_workspace(&mut conn, org, "api")
            .await
            .unwrap();
        catalog::grant(
            &mut conn,
            ws.workspace,
            &runner.to_string(),
            LeaseMode::Rw,
            None,
        )
        .await
        .unwrap();
        ws
    };
    let (status, lease) = call(
        &app,
        Method::POST,
        "/v1/leases",
        runner,
        json!({"mode": "rw", "branch": ws.branch}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{lease}");
    let creds: TempCredentials = serde_json::from_value(lease["credentials"].clone()).unwrap();
    assert!(creds.prefix.ends_with(&format!("o/{org}/")), "{creds:?}");
    let lease_id: Uuid = lease["id"].as_str().unwrap().parse().unwrap();

    // The runner seals a snapshot and uploads it through presigned PUTs.
    let lmk = Key32::generate();
    let rw_remote = remote(&creds, org);
    let v = Volume::mount(VolumeOptions {
        state_dir: dir.path().join("runner"),
        org,
        lineage: ws.lineage,
        mode: Mode::ReadWrite {
            branch: ws.branch,
            epoch: 1,
        },
        base: None,
        keys: VolumeKeys::new(&lmk, Some(&Key32::generate())),
        remote: Some(rw_remote),
        locations: None,
        pack_size: Default::default(),
        cache: Default::default(),
        owner: Owner::default(),
        compact_journal_at: 1 << 20,
    })
    .unwrap();
    let f = v.create(ROOT_INO, b"hello", Kind::File, 0o644).unwrap();
    v.write(f.ino, 0, &vec![7u8; 200_000]).unwrap();
    let sealed = v.checkpoint().unwrap();
    let sink = PresignedSink::new(Arc::new(Dwfs1 {
        app: app.clone(),
        runner,
        lease: lease_id,
    }));
    let up = v.store().upload(&sealed.snapshot_id, &sink).await.unwrap();
    assert!(!up.packs.is_empty());
    // Again: everything's there, and a PUT that can't overwrite is fine.
    v.store().upload(&sealed.snapshot_id, &sink).await.unwrap();
    let pack = up.packs[0];
    let again = Dwfs1 {
        app: app.clone(),
        runner,
        lease: lease_id,
    }
    .presign_with_headers(&[ObjectKey::Pack(pack)])
    .await
    .unwrap();
    if !again[0].url.starts_with("file://") {
        let mut req = reqwest::Client::new()
            .put(&again[0].url)
            .body("not the pack");
        for (k, val) in &again[0].headers {
            req = req.header(k, val);
        }
        assert_eq!(
            req.send().await.unwrap().status(),
            reqwest::StatusCode::PRECONDITION_FAILED
        );
    }

    let snapshot = sealed.snapshot_id.to_hex();
    let locations: Vec<Value> = up
        .locations
        .iter()
        .map(|l| json!({"id": hex(&l.id), "pack": l.pack_id.to_hex(), "offset": l.offset, "len": l.len}))
        .collect();
    let mut wrong = locations.clone();
    wrong[0]["len"] = json!(wrong[0]["len"].as_u64().unwrap() + 1);
    let (status, _) = call(
        &app,
        Method::POST,
        "/v1/locations",
        runner,
        json!({"lease": lease_id, "locations": wrong}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _) = call(
        &app,
        Method::POST,
        "/v1/locations",
        runner,
        json!({"lease": lease_id, "locations": [locations[0].clone(), locations[0].clone()]}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, body) = call(
        &app,
        Method::POST,
        "/v1/locations",
        runner,
        json!({"lease": lease_id, "locations": locations.clone()}),
    )
    .await;
    assert!(status.is_success(), "{body}");
    let (status, body) = call(
        &app,
        Method::POST,
        "/v1/locations",
        runner,
        json!({"lease": lease_id, "locations": locations}),
    )
    .await;
    assert!(status.is_success(), "{body}");
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/v1/branches/{}/commit", ws.branch),
        runner,
        json!({"lease": lease_id, "expected_parent": null, "epoch": 1, "snapshot": snapshot,
               "manifest_key": format!("o/{org}/snap/{snapshot}")}),
    )
    .await;
    assert_eq!(
        (status, body["outcome"].as_str()),
        (StatusCode::OK, Some("ok")),
        "{body}"
    );
    // apid checks the object is in the store before calling it Portable.
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/v1/snapshots/{snapshot}/portable"),
        runner,
        json!({"lease": lease_id}),
    )
    .await;
    assert!(status.is_success(), "{body}");

    // And the control plane parses what the runner wrote.
    let store = dwfs.object_store(&secrets_dir).unwrap();
    let bytes = store
        .get(&format!("o/{org}/snap/{snapshot}"))
        .await
        .unwrap()
        .unwrap();
    let o = dwfs_control::format::SnapshotObject::decode(&bytes).unwrap();
    assert_eq!(o.id().as_str(), snapshot);
    // A fresh read-only mount from the lease's credentials reads it back.
    let opts = VolumeOptions {
        state_dir: dir.path().join("reader"),
        org,
        lineage: ws.lineage,
        mode: Mode::ReadOnly,
        base: Some(sealed.snapshot_id),
        keys: VolumeKeys::new(&lmk, None),
        remote: Some(remote(&creds, org)),
        locations: None,
        pack_size: Default::default(),
        cache: Default::default(),
        owner: Owner::default(),
        compact_journal_at: 1 << 20,
    };
    let data = tokio::task::spawn_blocking(move || {
        let ro = Volume::mount(opts).unwrap();
        let f = ro.lookup(ROOT_INO, b"hello").unwrap();
        ro.read(f.ino, 0, 300_000).unwrap()
    })
    .await
    .unwrap();
    assert_eq!(data, vec![7u8; 200_000]);
}

fn hex(b: &[u8; 32]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_local_store(pool: PgPool) {
    round_trip(pool, "provider = \"local\"\npath = \"$DIR/objects\"", &[]).await;
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn an_s3_store(pool: PgPool) {
    let Ok(spec) = std::env::var("ANASTRO_TEST_S3") else {
        eprintln!("ANASTRO_TEST_S3 isn't set; skipping");
        return;
    };
    let [endpoint, bucket, key, secret] = spec.split_whitespace().collect::<Vec<_>>()[..] else {
        panic!("ANASTRO_TEST_S3: <endpoint> <bucket> <access key> <secret key>");
    };
    let store = format!(
        "provider = \"s3\"\nendpoint = \"{endpoint}\"\nbucket = \"{bucket}\"\nprefix = \"t-{}/\"\n\
         access_key_id = \"secret:s/key\"\nsecret_access_key = \"secret:s/secret\"\n\
         sts_role_arn = \"arn:aws:iam::000000000000:role/runners\"",
        Uuid::now_v7()
    );
    round_trip(pool, &store, &[("s/key", key), ("s/secret", secret)]).await;
}
