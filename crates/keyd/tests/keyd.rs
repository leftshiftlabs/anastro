//! Needs Postgres: `just db-up`, then DATABASE_URL (set by `just test`).

use std::sync::Arc;

use anastro_agent_proto::dwfs_key::{KeyKind, UnwrapRequest, UnwrapResponse, WrappedKey};
use anastro_agent_proto::lease::{LeaseClaims, LeaseMode, LeaseSigner};
use anastro_db::{Db, PgPool};
use anastro_dwfs_engine::crypto as engine;
use anastro_iroh_transport::{EndpointId, Peer, SecretKey};
use anastro_keyd::{Key, Keyd, admin_app, runner_app};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use time::{Duration, OffsetDateTime};
use tower::ServiceExt;
use uuid::Uuid;

struct World {
    keyd: Arc<Keyd>,
    signer: LeaseSigner,
    pool: PgPool,
    runner: EndpointId,
}

async fn world(pool: PgPool) -> World {
    let signer = LeaseSigner::from_hex(&"42".repeat(32)).unwrap();
    let keyd = Keyd::new(
        Db::from(pool.clone()),
        Key::from_hex(&"07".repeat(32)).unwrap(),
        signer.verifier(),
    );
    World {
        keyd,
        signer,
        pool,
        runner: SecretKey::generate().public(),
    }
}

async fn org(pool: &PgPool) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("insert into auth.orgs (id, name) values ($1, $2)")
        .bind(id)
        .bind(format!("org-{id}"))
        .execute(pool)
        .await
        .unwrap();
    id
}

async fn call(app: axum::Router, req: Request<Body>) -> (StatusCode, serde_json::Value) {
    let resp = app.oneshot(req).await.unwrap();
    let status = resp.status();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null),
    )
}

impl World {
    async fn generate(
        &self,
        org: Uuid,
        kind: KeyKind,
        lineage: Option<Uuid>,
    ) -> (StatusCode, serde_json::Value) {
        call(
            admin_app(self.keyd.clone()),
            Request::post(format!("/v1/orgs/{org}/keys"))
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({ "kind": kind, "lineage": lineage }).to_string(),
                ))
                .unwrap(),
        )
        .await
    }

    async fn wrapped(&self, org: Uuid, kind: KeyKind, lineage: Option<Uuid>) -> WrappedKey {
        let (status, body) = self.generate(org, kind, lineage).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        serde_json::from_value(body).unwrap()
    }

    fn token(&self, org: Uuid, lineage: Uuid, mode: LeaseMode, ttl: Duration) -> String {
        self.signer.sign(&LeaseClaims {
            lease: Uuid::now_v7(),
            org,
            workspace: Uuid::now_v7(),
            lineage,
            branch: None,
            snapshot: None,
            mode,
            epoch: 1,
            grant_generation: 0,
            runner: self.runner.to_string(),
            expires_at: OffsetDateTime::now_utc() + ttl,
        })
    }

    async fn ro_token(&self, org: Uuid, lineage: Uuid, ttl: Duration) -> (String, Uuid) {
        let workspace = Uuid::now_v7();
        let lease = Uuid::now_v7();
        let snapshot = format!("{}{}", "0".repeat(32), lease.simple());
        let expires_at = OffsetDateTime::now_utc() + ttl;
        sqlx::query("insert into dwfs.orgs (org_id) values ($1) on conflict do nothing")
            .bind(org)
            .execute(&self.pool)
            .await
            .unwrap();
        sqlx::query(
            "insert into dwfs.lineages (id, org_id) values ($1, $2) on conflict do nothing",
        )
        .bind(lineage)
        .bind(org)
        .execute(&self.pool)
        .await
        .unwrap();
        sqlx::query(
            "insert into dwfs.workspaces (id, org_id, lineage_id, name) values ($1, $2, $3, 'keyd-test')",
        )
        .bind(workspace)
        .bind(org)
        .bind(lineage)
        .execute(&self.pool)
        .await
        .unwrap();
        sqlx::query(
            "insert into dwfs.snapshots \
             (id, org_id, lineage_id, workspace_id, epoch, state, format_version, manifest_key, portable_at, \
              verified_at, verified_object_size, verified_object_digest, verified_manifest_digest, verified_body_digest) \
             values ($1, $2, $3, $4, 1, 'portable', '1.0', $5, now(), now(), 0, repeat('0', 64), repeat('0', 64), repeat('0', 64))",
        )
        .bind(&snapshot)
        .bind(org)
        .bind(lineage)
        .bind(workspace)
        .bind(format!("o/{org}/snap/{snapshot}"))
        .execute(&self.pool)
        .await
        .unwrap();
        sqlx::query(
            "insert into dwfs.grants (workspace_id, runner, mode, expires_at) values ($1, $2, 'ro', $3)",
        )
        .bind(workspace)
        .bind(self.runner.to_string())
        .bind(expires_at)
        .execute(&self.pool)
        .await
        .unwrap();
        sqlx::query(
            "insert into dwfs.leases \
             (id, org_id, workspace_id, lineage_id, snapshot_id, mode, epoch, runner, expires_at, grant_generation) \
             values ($1, $2, $3, $4, $5, 'ro', 1, $6, $7, 1)",
        )
        .bind(lease)
        .bind(org)
        .bind(workspace)
        .bind(lineage)
        .bind(&snapshot)
        .bind(self.runner.to_string())
        .bind(expires_at)
        .execute(&self.pool)
        .await
        .unwrap();
        (
            self.signer.sign(&LeaseClaims {
                lease,
                org,
                workspace,
                lineage,
                branch: None,
                snapshot: Some(snapshot),
                mode: LeaseMode::Ro,
                epoch: 1,
                grant_generation: 1,
                runner: self.runner.to_string(),
                expires_at,
            }),
            workspace,
        )
    }

    async fn unwrap(
        &self,
        from: EndpointId,
        token: String,
        keys: Vec<WrappedKey>,
    ) -> (StatusCode, serde_json::Value) {
        let mut req = Request::post("/v1/unwrap")
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::to_string(&UnwrapRequest { token, keys }).unwrap(),
            ))
            .unwrap();
        req.extensions_mut().insert(Peer(from));
        call(runner_app(self.keyd.clone()), req).await
    }
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn unwraps_only_what_the_lease_allows(pool: PgPool) {
    let w = world(pool).await;
    let org = org(&w.pool).await;
    let lineage = Uuid::now_v7();
    let ock = w.wrapped(org, KeyKind::Ock, None).await;
    let lmk = w.wrapped(org, KeyKind::Lmk, Some(lineage)).await;
    let rw = w.token(org, lineage, LeaseMode::Rw, Duration::seconds(60));

    let (status, body) = w
        .unwrap(w.runner, rw.clone(), vec![ock.clone(), lmk.clone()])
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let keys: UnwrapResponse = serde_json::from_value(body).unwrap();
    assert_eq!(keys.keys.len(), 2);
    assert_ne!(keys.keys[0].key, keys.keys[1].key);
    assert_eq!(keys.keys[1].lineage, Some(lineage));
    // The same key every time.
    let (_, again) = w.unwrap(w.runner, rw.clone(), vec![ock.clone()]).await;
    assert_eq!(again["keys"][0]["key"], keys.keys[0].key.as_str());

    // From another endpoint than the token's runner.
    let (status, _) = w
        .unwrap(
            SecretKey::generate().public(),
            rw.clone(),
            vec![lmk.clone()],
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // An RO lease gets the LMK and not the OCK.
    let (ro, ro_workspace) = w.ro_token(org, lineage, Duration::seconds(60)).await;
    assert_eq!(
        w.unwrap(w.runner, ro.clone(), vec![lmk.clone()]).await.0,
        StatusCode::OK
    );
    assert_eq!(
        w.unwrap(w.runner, ro.clone(), vec![ock.clone()]).await.0,
        StatusCode::FORBIDDEN
    );
    sqlx::query(
        "update dwfs.grants set revoked_at = now(), generation = generation + 1 \
         where workspace_id = $1 and runner = $2",
    )
    .bind(ro_workspace)
    .bind(w.runner.to_string())
    .execute(&w.pool)
    .await
    .unwrap();
    assert_eq!(
        w.unwrap(w.runner, ro, vec![lmk.clone()]).await.0,
        StatusCode::FORBIDDEN,
        "a token from the revoked grant generation is stale"
    );
    // Another lineage's LMK, even relabeled as this one's.
    let other = w.wrapped(org, KeyKind::Lmk, Some(Uuid::now_v7())).await;
    assert_eq!(
        w.unwrap(w.runner, rw.clone(), vec![other.clone()]).await.0,
        StatusCode::FORBIDDEN
    );
    let relabeled = WrappedKey {
        lineage: Some(lineage),
        ..other
    };
    assert_eq!(
        w.unwrap(w.runner, rw.clone(), vec![relabeled]).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    // Another org's key under this org's lease.
    let elsewhere = org_key(&w).await;
    assert_eq!(
        w.unwrap(w.runner, rw.clone(), vec![elsewhere]).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    // Expired, and signed by another key.
    let expired = w.token(org, lineage, LeaseMode::Rw, Duration::seconds(-1));
    assert_eq!(
        w.unwrap(w.runner, expired, vec![lmk.clone()]).await.0,
        StatusCode::UNAUTHORIZED
    );
    let forged = LeaseSigner::from_hex(&"43".repeat(32))
        .unwrap()
        .sign(&LeaseClaims {
            lease: Uuid::now_v7(),
            org,
            workspace: Uuid::now_v7(),
            lineage,
            branch: None,
            snapshot: None,
            mode: LeaseMode::Rw,
            epoch: 1,
            grant_generation: 0,
            runner: w.runner.to_string(),
            expires_at: OffsetDateTime::now_utc() + Duration::seconds(60),
        });
    assert_eq!(
        w.unwrap(w.runner, forged, vec![lmk.clone()]).await.0,
        StatusCode::UNAUTHORIZED
    );

    // Every unwrap that succeeded is on record.
    let logged: (i64,) = sqlx::query_as(
        "select count(*) from core.events where type = 'key.unwrapped' and subject = $1",
    )
    .bind(format!("org:{org}"))
    .fetch_one(&w.pool)
    .await
    .unwrap();
    assert_eq!(logged.0, 3);

    // Shredded: nothing unwraps, and no new key is made.
    let (status, _) = call(
        admin_app(w.keyd.clone()),
        Request::delete(format!("/v1/orgs/{org}/kek"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(w.unwrap(w.runner, rw, vec![lmk]).await.0, StatusCode::GONE);
    assert_eq!(
        w.generate(org, KeyKind::Ock, None).await.0,
        StatusCode::GONE
    );
}

async fn org_key(w: &World) -> WrappedKey {
    let other = org(&w.pool).await;
    w.wrapped(other, KeyKind::Ock, None).await
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn every_org_gets_a_kek(pool: PgPool) {
    let w = world(pool).await;
    let (a, b) = (org(&w.pool).await, org(&w.pool).await);
    w.keyd.sweep().await.unwrap();
    let keks: Vec<(Uuid,)> = sqlx::query_as("select org_id from keyd.org_keks order by org_id")
        .fetch_all(&w.pool)
        .await
        .unwrap();
    assert_eq!(keks, [(a,), (b,)]);
    // An org that doesn't exist gets none.
    assert_eq!(
        w.generate(Uuid::now_v7(), KeyKind::Ock, None).await.0,
        StatusCode::NOT_FOUND
    );
    // An LMK needs its lineage; an OCK has none.
    assert_eq!(
        w.generate(a, KeyKind::Lmk, None).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        w.generate(a, KeyKind::Ock, Some(Uuid::now_v7())).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );

    // Another root key can't open them.
    let stranger = Keyd::new(
        Db::from(w.pool.clone()),
        Key::from_hex(&"08".repeat(32)).unwrap(),
        w.signer.verifier(),
    );
    let err = stranger.ensure_kek(a).await.err().unwrap();
    assert_eq!(err.status, StatusCode::SERVICE_UNAVAILABLE);
}

async fn has_kek(pool: &PgPool, org: Uuid, within: std::time::Duration) -> bool {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        let found: bool =
            sqlx::query_scalar("select exists (select from keyd.org_keks where org_id = $1)")
                .bind(org)
                .fetch_one(pool)
                .await
                .unwrap();
        if found || tokio::time::Instant::now() > deadline {
            return found;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_new_org_rings_for_its_kek(pool: PgPool) {
    let w = world(pool).await;
    let first = org(&w.pool).await;
    // Sweeping only hourly: the doorbell is what gives a new org its KEK.
    let watch = tokio::spawn(w.keyd.clone().watch(std::time::Duration::from_secs(3600)));
    // The first sweep runs once it listens.
    assert!(has_kek(&w.pool, first, std::time::Duration::from_secs(10)).await);
    let second = org(&w.pool).await;
    assert!(
        has_kek(&w.pool, second, std::time::Duration::from_secs(3)).await,
        "the doorbell woke keyd"
    );
    watch.abort();
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_deleted_org_gets_no_new_kek(pool: PgPool) {
    let w = world(pool).await;
    let org = org(&w.pool).await;
    sqlx::query("insert into dwfs.orgs (org_id) values ($1)")
        .bind(org)
        .execute(&w.pool)
        .await
        .unwrap();
    sqlx::query("insert into dwfs.lineages (id, org_id) values ($1, $2)")
        .bind(Uuid::now_v7())
        .bind(org)
        .execute(&w.pool)
        .await
        .unwrap();
    w.keyd.sweep().await.unwrap();
    assert!(has_kek(&w.pool, org, std::time::Duration::ZERO).await);
    assert_eq!(
        anastro_db::orgs::delete_org(&Db::from(w.pool.clone()), org, "user:test")
            .await
            .unwrap(),
        anastro_db::orgs::Delete::Deleted
    );
    let watch = tokio::spawn(w.keyd.clone().watch(std::time::Duration::from_millis(50)));
    let newer = self::org(&w.pool).await;
    assert!(has_kek(&w.pool, newer, std::time::Duration::from_secs(3)).await);
    w.keyd.sweep().await.unwrap();
    watch.abort();
    assert!(!has_kek(&w.pool, org, std::time::Duration::ZERO).await);
    assert_eq!(
        w.keyd.ensure_kek(org).await.err().unwrap().status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        w.generate(org, KeyKind::Ock, None).await.0,
        StatusCode::NOT_FOUND
    );
    assert!(!has_kek(&w.pool, org, std::time::Duration::ZERO).await);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn an_org_gone_mid_sweep_doesnt_stop_it(pool: PgPool) {
    let w = world(pool).await;
    let (gone, kept) = (org(&w.pool).await, org(&w.pool).await);
    // As if `gone` were deleted between the sweep's query and its KEK.
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "create function public.gone() returns trigger language plpgsql as $$ begin \
           if new.org_id = '{gone}' then raise foreign_key_violation; end if; \
           return new; end $$"
    )))
    .execute(&w.pool)
    .await
    .unwrap();
    sqlx::query(
        "create trigger gone before insert on keyd.org_keks \
         for each row execute function public.gone()",
    )
    .execute(&w.pool)
    .await
    .unwrap();
    w.keyd.sweep().await.unwrap();
    assert!(has_kek(&w.pool, kept, std::time::Duration::ZERO).await);
    assert!(!has_kek(&w.pool, gone, std::time::Duration::ZERO).await);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_new_lineage_rings_for_its_lmk(pool: PgPool) {
    let w = world(pool).await;
    let org = org(&w.pool).await;
    sqlx::query("insert into dwfs.orgs (org_id) values ($1)")
        .bind(org)
        .execute(&w.pool)
        .await
        .unwrap();
    let watch = tokio::spawn(w.keyd.clone().watch(std::time::Duration::from_secs(3600)));
    // The first sweep wraps the org's OCK last: the lineage comes after it.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    while !sqlx::query_scalar::<_, bool>(
        "select wrapped_ock is not null from dwfs.orgs where org_id = $1",
    )
    .bind(org)
    .fetch_one(&w.pool)
    .await
    .unwrap()
    {
        assert!(tokio::time::Instant::now() < deadline, "the first sweep");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let lineage = Uuid::now_v7();
    sqlx::query("insert into dwfs.lineages (id, org_id) values ($1, $2)")
        .bind(lineage)
        .bind(org)
        .execute(&w.pool)
        .await
        .unwrap();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        let wrapped: bool =
            sqlx::query_scalar("select wrapped_lmk is not null from dwfs.lineages where id = $1")
                .bind(lineage)
                .fetch_one(&w.pool)
                .await
                .unwrap();
        if wrapped {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the doorbell woke keyd for the lineage"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    watch.abort();
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn the_catalog_gets_its_wrapped_keys(pool: PgPool) {
    use data_encoding::BASE64;
    let w = world(pool).await;
    let org = org(&w.pool).await;
    let lineage = Uuid::now_v7();
    sqlx::query("insert into dwfs.orgs (org_id) values ($1)")
        .bind(org)
        .execute(&w.pool)
        .await
        .unwrap();
    sqlx::query("insert into dwfs.lineages (id, org_id) values ($1, $2)")
        .bind(lineage)
        .bind(org)
        .execute(&w.pool)
        .await
        .unwrap();
    w.keyd.sweep().await.unwrap();
    let (ock, lmk): (Vec<u8>, Vec<u8>) = sqlx::query_as(
        "select o.wrapped_ock, l.wrapped_lmk from dwfs.orgs o, dwfs.lineages l where o.org_id = $1 and l.id = $2",
    )
    .bind(org)
    .bind(lineage)
    .fetch_one(&w.pool)
    .await
    .unwrap();
    // Kept on the next sweep.
    w.keyd.sweep().await.unwrap();
    let again: (Vec<u8>,) = sqlx::query_as("select wrapped_ock from dwfs.orgs where org_id = $1")
        .bind(org)
        .fetch_one(&w.pool)
        .await
        .unwrap();
    assert_eq!(again.0, ock);

    // What a runner sends back, base64 as the lease carries them.
    let token = w.token(org, lineage, LeaseMode::Rw, Duration::seconds(60));
    let keys = vec![
        WrappedKey {
            kind: KeyKind::Lmk,
            lineage: Some(lineage),
            wrapped: BASE64.encode(&lmk),
        },
        WrappedKey {
            kind: KeyKind::Ock,
            lineage: None,
            wrapped: BASE64.encode(&ock),
        },
    ];
    let (status, body) = w.unwrap(w.runner, token, keys).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let resp: UnwrapResponse = serde_json::from_value(body).unwrap();
    assert_eq!(resp.keys.len(), 2);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn apid_reaches_keyd_over_its_socket(pool: PgPool) {
    let w = world(pool).await;
    let org = org(&w.pool).await;
    let dir = std::env::temp_dir().join(format!("keyd-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    let socket = dir.join("admin.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    tokio::spawn(axum::serve(listener, admin_app(w.keyd.clone())).into_future());

    let admin = anastro_keyd::client::Admin::new(&socket);
    let lineage = Uuid::now_v7();
    let lmk = admin
        .generate(org, KeyKind::Lmk, Some(lineage))
        .await
        .unwrap();
    assert_eq!((lmk.kind, lmk.lineage), (KeyKind::Lmk, Some(lineage)));
    let (token, _) = w.ro_token(org, lineage, Duration::seconds(60)).await;
    assert_eq!(w.unwrap(w.runner, token, vec![lmk]).await.0, StatusCode::OK);
    admin.shred(org).await.unwrap();
    let err = admin.shred(org).await.unwrap_err();
    assert!(err.to_string().contains("404"), "{err}");
    std::fs::remove_dir_all(&dir).ok();
}

/// The engine's `KeyProvider` over `dwfs-key/1`, as `dwfsd` calls `keyd`.
struct Provider {
    keyd: Arc<Keyd>,
    runner: EndpointId,
}

#[async_trait::async_trait]
impl engine::KeyProvider for Provider {
    async fn unwrap(
        &self,
        req: engine::UnwrapRequest<'_>,
    ) -> anastro_dwfs_engine::Result<engine::Key32> {
        let body = UnwrapRequest {
            token: req.lease_token.into(),
            keys: vec![req.wire()],
        };
        let mut http = Request::post("/v1/unwrap")
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_string(&body).unwrap()))
            .unwrap();
        http.extensions_mut().insert(Peer(self.runner));
        let (status, body) = call(runner_app(self.keyd.clone()), http).await;
        if status != StatusCode::OK {
            return Err(anastro_dwfs_engine::Error::Key(format!("{status}: {body}")));
        }
        let r: UnwrapResponse = serde_json::from_value(body).unwrap();
        engine::unwrapped(&r.keys[0])
    }
}

/// `keyd` and the engine agree on wrapped keys (§13.13): what `keyd` wraps,
/// the engine's in-process provider opens with the org's KEK, and the
/// engine's unwrap requests, sent to `keyd`, give the same keys.
#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn the_engine_unwraps_what_keyd_wraps(pool: PgPool) {
    use engine::KeyProvider;
    let w = world(pool).await;
    let org = org(&w.pool).await;
    let lineage = Uuid::now_v7();
    let ock = w.wrapped(org, KeyKind::Ock, None).await;
    let lmk = w.wrapped(org, KeyKind::Lmk, Some(lineage)).await;
    let (ock, lmk) = (
        engine::decode_wrapped(&ock.wrapped).unwrap(),
        engine::decode_wrapped(&lmk.wrapped).unwrap(),
    );
    let kek = w.keyd.ensure_kek(org).await.unwrap();
    let local = engine::LocalKeyProvider::new(engine::Key32::from_bytes(*kek.bytes()));
    let keyd = Provider {
        keyd: w.keyd.clone(),
        runner: w.runner,
    };
    let rw = w.token(org, lineage, LeaseMode::Rw, Duration::seconds(60));
    for (kind, wrapped) in [(engine::KeyKind::Ock, &ock), (engine::KeyKind::Lmk, &lmk)] {
        let req = || engine::UnwrapRequest {
            lease_token: &rw,
            kind,
            org,
            lineage,
            wrapped,
        };
        let a = local.unwrap(req()).await.unwrap();
        let b = keyd.unwrap(req()).await.unwrap();
        assert_eq!(a, b, "{kind:?}");
    }
    engine::unwrap_volume_keys(&keyd, &rw, org, lineage, &lmk, Some(&ock))
        .await
        .unwrap();
    // An RO lease gets the LMK and no OCK.
    let (ro, _) = w.ro_token(org, lineage, Duration::seconds(60)).await;
    engine::unwrap_volume_keys(&keyd, &ro, org, lineage, &lmk, None)
        .await
        .unwrap();
    assert!(
        engine::unwrap_volume_keys(&keyd, &ro, org, lineage, &lmk, Some(&ock))
            .await
            .is_err()
    );
    // And the engine's own wrap is keyd's: keyd unwraps it.
    let mine = engine::Key32::generate();
    let wrapped = engine::wrap_key(
        &engine::Key32::from_bytes(*kek.bytes()),
        engine::KeyKind::Lmk,
        org,
        lineage,
        &mine,
    );
    let got = keyd
        .unwrap(engine::UnwrapRequest {
            lease_token: &rw,
            kind: engine::KeyKind::Lmk,
            org,
            lineage,
            wrapped: &wrapped,
        })
        .await
        .unwrap();
    assert_eq!(got, mine);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn root_rotation_preserves_keks_and_never_revives_a_shred(pool: PgPool) {
    let w = world(pool.clone()).await;
    let org = org(&pool).await;
    let wrapped = w.wrapped(org, KeyKind::Ock, None).await;
    let rotated = Keyd::with_previous(
        Db::from(pool.clone()),
        Key::from_hex(&"09".repeat(32)).unwrap(),
        w.signer.verifier(),
        Some(Key::from_hex(&"07".repeat(32)).unwrap()),
    );
    let before: (Vec<u8>,) = sqlx::query_as("select sealed from keyd.org_keks where org_id=$1")
        .bind(org)
        .fetch_one(&pool)
        .await
        .unwrap();
    let st = rotated.rekey().await.unwrap();
    assert_eq!(st.rewrapped, 1);
    assert_eq!(st.remaining, 0);
    assert_eq!(rotated.rekey().await.unwrap().rewrapped, 0);
    let after: (Vec<u8>,) = sqlx::query_as("select sealed from keyd.org_keks where org_id=$1")
        .bind(org)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_ne!(before, after);
    let old_kek = Key::from_hex(&"07".repeat(32))
        .unwrap()
        .open(
            &[b"anastro/keyd/kek/1\0".as_slice(), org.as_bytes()].concat(),
            &before.0,
        )
        .unwrap();
    let new_kek = Key::from_hex(&"09".repeat(32))
        .unwrap()
        .open(
            &[b"anastro/keyd/kek/1\0".as_slice(), org.as_bytes()].concat(),
            &after.0,
        )
        .unwrap();
    assert_eq!(*old_kek, *new_kek);
    assert!(!wrapped.wrapped.is_empty());
    let (status, _) = call(
        admin_app(rotated.clone()),
        Request::delete(format!("/v1/orgs/{org}/kek"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(rotated.rekey().await.unwrap().rewrapped, 0);
    assert_eq!(
        rotated.ensure_kek(org).await.err().unwrap().status,
        StatusCode::GONE
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn repeated_current_root_finishes_without_rewrapping(pool: PgPool) {
    let w = world(pool.clone()).await;
    let org = org(&pool).await;
    w.wrapped(org, KeyKind::Ock, None).await;
    let repeated = Keyd::with_previous(
        Db::from(pool.clone()),
        Key::from_hex(&"07".repeat(32)).unwrap(),
        w.signer.verifier(),
        Some(Key::from_hex(&"07".repeat(32)).unwrap()),
    );
    let before: Vec<u8> = sqlx::query_scalar("select sealed from keyd.org_keks where org_id=$1")
        .bind(org)
        .fetch_one(&pool)
        .await
        .unwrap();
    let st = tokio::time::timeout(std::time::Duration::from_secs(2), repeated.rekey())
        .await
        .expect("identical root keys must not loop")
        .unwrap();
    assert_eq!(st.rewrapped, 0);
    assert_eq!(st.remaining, 0);
    let after: Vec<u8> = sqlx::query_scalar("select sealed from keyd.org_keks where org_id=$1")
        .bind(org)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(before, after);
}
