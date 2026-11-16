//! The lease-token compatibility break against the vulnerable keyd release.
//!
//! `pre_fix` is the token code from 974de7cde067115681a9b63d8f1f833cd574a827,
//! the parent of the original grant-generation fix. The endpoint below keeps
//! that keyd's authorization and unwrap sequence, but calls it in-process so
//! the test can run against the database migrated by the current tree.

use anastro_agent_proto::dwfs_key::{
    KeyKind, UnwrapRequest, UnwrapResponse, UnwrappedKey, WrappedKey, wrap,
};
use anastro_agent_proto::lease::{LeaseClaims, LeaseMode, LeaseSigner};
use anastro_db::{Db, PgPool};
use anastro_iroh_transport::{EndpointId, Peer, SecretKey};
use anastro_keyd::{Key, Keyd, admin_app, runner_app};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use data_encoding::BASE64;
use http_body_util::BodyExt;
use time::{Duration, OffsetDateTime};
use tower::ServiceExt;
use uuid::Uuid;

use dwfs_control::catalog::{self, Error, LeaseTiming};

mod pre_fix {
    // Copied from crates/agent-proto/src/lease.rs at
    // 974de7cde067115681a9b63d8f1f833cd574a827. In particular, serde ignores
    // unknown claims and this version has no grant_generation field.
    use data_encoding::{BASE64URL_NOPAD, HEXLOWER_PERMISSIVE};
    use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
    use serde::{Deserialize, Serialize};
    use time::OffsetDateTime;
    use uuid::Uuid;

    pub const DOMAIN: &[u8] = b"anastro-dwfs-lease/1\n";
    const PREFIX: &str = "dwfs1.";

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "lowercase")]
    pub enum LeaseMode {
        Rw,
        Ro,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct LeaseClaims {
        pub lease: Uuid,
        pub org: Uuid,
        pub workspace: Uuid,
        pub lineage: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub branch: Option<Uuid>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub snapshot: Option<String>,
        pub mode: LeaseMode,
        pub epoch: u64,
        pub runner: String,
        #[serde(rename = "exp", with = "time::serde::timestamp")]
        pub expires_at: OffsetDateTime,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum LeaseError {
        Malformed,
        BadSignature,
        Expired,
        BadKey,
    }

    pub struct LeaseSigner(SigningKey);

    impl LeaseSigner {
        pub fn from_hex(secret: &str) -> Result<Self, LeaseError> {
            Ok(Self(SigningKey::from_bytes(&key32(secret)?)))
        }

        pub fn sign(&self, claims: &LeaseClaims) -> String {
            let json = serde_json::to_vec(claims).expect("claims serialize");
            let sig = self.0.sign(&message(&json));
            format!(
                "{PREFIX}{}.{}",
                BASE64URL_NOPAD.encode(&json),
                BASE64URL_NOPAD.encode(&sig.to_bytes())
            )
        }

        pub fn verifier(&self) -> LeaseVerifier {
            LeaseVerifier(self.0.verifying_key())
        }
    }

    #[derive(Debug, Clone)]
    pub struct LeaseVerifier(VerifyingKey);

    impl LeaseVerifier {
        pub fn verify(&self, token: &str, now: OffsetDateTime) -> Result<LeaseClaims, LeaseError> {
            let (claims, sig) = token
                .strip_prefix(PREFIX)
                .and_then(|t| t.split_once('.'))
                .ok_or(LeaseError::Malformed)?;
            let json = BASE64URL_NOPAD
                .decode(claims.as_bytes())
                .map_err(|_| LeaseError::Malformed)?;
            let sig: [u8; 64] = BASE64URL_NOPAD
                .decode(sig.as_bytes())
                .ok()
                .and_then(|s| s.try_into().ok())
                .ok_or(LeaseError::Malformed)?;
            self.0
                .verify_strict(&message(&json), &Signature::from_bytes(&sig))
                .map_err(|_| LeaseError::BadSignature)?;
            let claims: LeaseClaims =
                serde_json::from_slice(&json).map_err(|_| LeaseError::Malformed)?;
            if claims.expires_at <= now {
                return Err(LeaseError::Expired);
            }
            Ok(claims)
        }
    }

    fn message(json: &[u8]) -> Vec<u8> {
        [DOMAIN, json].concat()
    }

    fn key32(hex: &str) -> Result<[u8; 32], LeaseError> {
        HEXLOWER_PERMISSIVE
            .decode(hex.trim().as_bytes())
            .ok()
            .and_then(|k| k.try_into().ok())
            .ok_or(LeaseError::BadKey)
    }
}

/// The unwrap path from the pre-fix keyd. It deliberately has no live grant
/// lookup. This is test-only historical code, not a compatibility endpoint.
struct PreFixKeyd {
    db: Db,
    root: Key,
    verifier: pre_fix::LeaseVerifier,
}

impl PreFixKeyd {
    async fn unwrap(
        &self,
        peer: EndpointId,
        req: UnwrapRequest,
    ) -> Result<UnwrapResponse, StatusCode> {
        let claims = self
            .verifier
            .verify(&req.token, OffsetDateTime::now_utc())
            .map_err(|_| StatusCode::UNAUTHORIZED)?;
        if claims.runner.parse::<EndpointId>().ok() != Some(peer) {
            return Err(StatusCode::FORBIDDEN);
        }
        for key in &req.keys {
            match key.kind {
                KeyKind::Ock if claims.mode != pre_fix::LeaseMode::Rw => {
                    return Err(StatusCode::FORBIDDEN);
                }
                KeyKind::Lmk if key.lineage != Some(claims.lineage) => {
                    return Err(StatusCode::FORBIDDEN);
                }
                _ => {}
            }
        }

        let (sealed, root_key_id): (Option<Vec<u8>>, Vec<u8>) =
            sqlx::query_as("select sealed, root_key_id from keyd.org_keks where org_id = $1")
                .bind(claims.org)
                .fetch_one(self.db.pool())
                .await
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        if root_key_id != self.root.id() {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let sealed = sealed.ok_or(StatusCode::GONE)?;
        let kek_aad = [b"anastro/keyd/kek/1\0".as_slice(), claims.org.as_bytes()].concat();
        let kek = self
            .root
            .open(&kek_aad, &sealed)
            .and_then(|plain| Key::from_slice(&plain))
            .ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;
        let keys = req
            .keys
            .iter()
            .map(|key| {
                let lineage = (key.kind == KeyKind::Lmk).then_some(claims.lineage);
                let sealed = BASE64
                    .decode(key.wrapped.as_bytes())
                    .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
                let plain = kek
                    .open(&wrap::aad(claims.org, key.kind, lineage), &sealed)
                    .ok_or(StatusCode::UNPROCESSABLE_ENTITY)?;
                Ok(UnwrappedKey {
                    kind: key.kind,
                    lineage,
                    key: BASE64.encode(&plain),
                })
            })
            .collect::<Result<Vec<_>, StatusCode>>()?;
        let kinds: Vec<KeyKind> = keys.iter().map(|key| key.kind).collect();
        let mut conn = self
            .db
            .write()
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        anastro_db::emit_event(
            &mut *conn,
            "key.unwrapped",
            &format!("org:{}", claims.org),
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
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        Ok(UnwrapResponse { keys })
    }
}

async fn call_current(
    keyd: &std::sync::Arc<Keyd>,
    peer: EndpointId,
    token: &str,
    key: &WrappedKey,
) -> (StatusCode, serde_json::Value) {
    let mut request = Request::post("/v1/unwrap")
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::to_vec(&UnwrapRequest {
                token: token.to_owned(),
                keys: vec![key.clone()],
            })
            .unwrap(),
        ))
        .unwrap();
    request.extensions_mut().insert(Peer(peer));
    let response = runner_app(keyd.clone()).oneshot(request).await.unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null),
    )
}

async fn generate_lmk(keyd: &std::sync::Arc<Keyd>, org: Uuid, lineage: Uuid) -> WrappedKey {
    let response = admin_app(keyd.clone())
        .oneshot(
            Request::post(format!("/v1/orgs/{org}/keys"))
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({"kind": "lmk", "lineage": lineage}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap()
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn v2_tokens_fence_pre_fix_keyd_and_revocation_stays_live(pool: PgPool) {
    const LEASE_KEY: &str = "42c142c142c142c142c142c142c142c142c142c142c142c142c142c142c142c1";
    const ROOT_KEY: &str = "0707070707070707070707070707070707070707070707070707070707070707";

    let db = Db::from(pool.clone());
    let signer = LeaseSigner::from_hex(LEASE_KEY).unwrap();
    let current = Keyd::new(
        db.clone(),
        Key::from_hex(ROOT_KEY).unwrap(),
        signer.verifier(),
    );
    let old_signer = pre_fix::LeaseSigner::from_hex(LEASE_KEY).unwrap();
    let old = PreFixKeyd {
        db: db.clone(),
        root: Key::from_hex(ROOT_KEY).unwrap(),
        verifier: old_signer.verifier(),
    };
    let runner = SecretKey::generate().public();
    let org = Uuid::now_v7();
    let workspace = Uuid::now_v7();
    let lineage = Uuid::now_v7();
    let lease = Uuid::now_v7();
    let snapshot = format!("{}{}", "0".repeat(32), lease.simple());
    let expires_at = OffsetDateTime::now_utc() + Duration::minutes(5);

    sqlx::query("insert into auth.orgs (id, name) values ($1, $2)")
        .bind(org)
        .bind(format!("rollout-{org}"))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("insert into dwfs.orgs (org_id) values ($1)")
        .bind(org)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("insert into dwfs.lineages (id, org_id) values ($1, $2)")
        .bind(lineage)
        .bind(org)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "insert into dwfs.workspaces (id, org_id, lineage_id, name) values ($1, $2, $3, 'rollout')",
    )
    .bind(workspace)
    .bind(org)
    .bind(lineage)
    .execute(&pool)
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
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into dwfs.grants (workspace_id, runner, mode, expires_at) values ($1, $2, 'ro', $3)",
    )
    .bind(workspace)
    .bind(runner.to_string())
    .bind(expires_at)
    .execute(&pool)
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
    .bind(runner.to_string())
    .bind(expires_at)
    .execute(&pool)
    .await
    .unwrap();

    let lmk = generate_lmk(&current, org, lineage).await;
    let old_token = old_signer.sign(&pre_fix::LeaseClaims {
        lease,
        org,
        workspace,
        lineage,
        branch: None,
        snapshot: Some(snapshot.clone()),
        mode: pre_fix::LeaseMode::Ro,
        epoch: 1,
        runner: runner.to_string(),
        expires_at,
    });
    let token = signer.sign(&LeaseClaims {
        lease,
        org,
        workspace,
        lineage,
        branch: None,
        snapshot: Some(snapshot),
        mode: LeaseMode::Ro,
        epoch: 1,
        grant_generation: 1,
        runner: runner.to_string(),
        expires_at,
    });
    let request = |token: String| UnwrapRequest {
        token,
        keys: vec![lmk.clone()],
    };

    assert_eq!(
        old.unwrap(runner, request(old_token.clone()))
            .await
            .unwrap()
            .keys
            .len(),
        1,
        "the historical endpoint can unwrap a v1 token against the migrated database"
    );
    assert!(
        matches!(
            old.unwrap(runner, request(token.clone())).await,
            Err(StatusCode::UNAUTHORIZED)
        ),
        "the v2 prefix and signature domain are a hard compatibility break"
    );
    assert_eq!(
        call_current(&current, runner, &old_token, &lmk).await.0,
        StatusCode::UNAUTHORIZED,
        "downgrading the issuer also fails closed"
    );
    assert_eq!(
        call_current(&current, runner, &token, &lmk).await.0,
        StatusCode::OK,
        "current keyd accepts a current token while its grant is live"
    );

    assert!(
        catalog::revoke_grant(
            &mut db.write().await.unwrap(),
            workspace,
            &runner.to_string(),
        )
        .await
        .unwrap()
    );
    assert_eq!(
        call_current(&current, runner, &token, &lmk).await.0,
        StatusCode::FORBIDDEN,
        "revocation blocks an already-issued current token"
    );
    assert!(matches!(
        catalog::renew_lease(
            &mut db.write().await.unwrap(),
            &runner.to_string(),
            lease,
            LeaseTiming::default(),
        )
        .await,
        Err(Error::Forbidden(_) | Error::Conflict(_))
    ));
}
