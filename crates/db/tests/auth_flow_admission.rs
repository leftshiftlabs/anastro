//! Authentication-flow admission races and reserved capacity. Needs Postgres.

use anastro_db::admission::Source;
use anastro_db::auth::{self, Identity};
use anastro_db::oidc::{self, Login, Purpose};
use anastro_db::passkeys;
use anastro_db::sessions::{self, AuthMethod, Lifetimes};
use anastro_db::{Db, PgPool};
use serde_json::json;
use uuid::Uuid;

async fn fill_public_passkeys(pool: &PgPool, count: i64) {
    sqlx::query(
        "insert into auth.webauthn_challenges \
           (id, kind, rp_id, state, expires_at, source_hash) \
         select ('00000000-0000-0000-0000-' || lpad(i::text, 12, '0'))::uuid, \
                'sign_in', 'localhost', '{}'::jsonb, now() + interval '5 minutes', \
                decode(repeat(md5(('source-' || i)::text), 2), 'hex') \
         from generate_series(1, $1) i",
    )
    .bind(count)
    .execute(pool)
    .await
    .unwrap();
}

async fn fill_public_oidc(pool: &PgPool, count: i64) {
    sqlx::query(
        "insert into auth.oidc_logins \
           (state_hash, binding_hash, provider, purpose, nonce, pkce_verifier, \
            redirect_uri, name, return_to, expires_at, source_hash) \
         select decode(repeat(md5(('state-' || i)::text), 2), 'hex'), \
                decode(repeat(md5(('binding-' || i)::text), 2), 'hex'), \
                'test', 'sign_in', 'nonce', 'pkce', 'http://localhost/callback', \
                'browser', '/', now() + interval '10 minutes', \
                decode(repeat(md5(('source-' || i)::text), 2), 'hex') \
         from generate_series(1, $1) i",
    )
    .bind(count)
    .execute(pool)
    .await
    .unwrap();
}

fn oidc_login(purpose: Purpose, user: Option<Uuid>, session: Option<Uuid>) -> Login {
    Login {
        provider: "test".into(),
        purpose,
        user_id: user,
        session_id: session,
        nonce: "nonce".into(),
        pkce_verifier: "pkce".into(),
        redirect_uri: "http://localhost/callback".into(),
        name: "browser".into(),
        return_to: "/".into(),
        enrollment_id: None,
        user_name: None,
    }
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn concurrent_passkey_starts_cannot_cross_the_public_cap(pool: PgPool) {
    let public_cap = passkeys::MAX_PENDING_CHALLENGES - passkeys::RESERVED_PENDING_CHALLENGES;
    fill_public_passkeys(&pool, public_cap - 10).await;
    let db = Db::from(pool.clone());
    let mut starts = Vec::new();
    for i in 0..32 {
        let db = db.clone();
        starts.push(tokio::spawn(async move {
            passkeys::reserve_sign_in(&db, "localhost", Source::new(format!("racer-{i}")))
                .await
                .unwrap()
        }));
    }
    let mut admitted = 0;
    for start in starts {
        admitted += start.await.unwrap().is_some() as i64;
    }
    assert_eq!(admitted, 10);
    let (live,): (i64,) = sqlx::query_as(
        "select count(*) from auth.webauthn_challenges where kind = 'sign_in' and expires_at > now()",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(live, public_cap);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn passkey_recovery_keeps_reserved_capacity_and_expiry_recovers(pool: PgPool) {
    let db = Db::from(pool.clone());
    auth::bootstrap_admin(&db, "admin", "device").await.unwrap();
    let Some(Identity::User { id: admin, .. }) = auth::identify(&db, "device").await.unwrap()
    else {
        panic!("admin wasn't created");
    };
    let recovery = anastro_db::enrollments::recovery(&db, admin, admin, "recovery-link-key")
        .await
        .unwrap()
        .unwrap();
    let public_cap = passkeys::MAX_PENDING_CHALLENGES - passkeys::RESERVED_PENDING_CHALLENGES;
    fill_public_passkeys(&pool, public_cap).await;
    let victim_source = Source::new("victim");

    assert!(
        passkeys::reserve_sign_in(&db, "localhost", victim_source)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        passkeys::put_enroll_challenge(
            &db,
            recovery.id,
            "localhost",
            json!({ "recovery": true }),
            victim_source,
        )
        .await
        .unwrap()
        .is_some(),
        "public exhaustion must not consume recovery capacity"
    );
    for i in 1..passkeys::MAX_PENDING_CHALLENGES_PER_ENROLLMENT {
        assert!(
            passkeys::put_enroll_challenge(
                &db,
                recovery.id,
                "localhost",
                json!({ "attempt": i }),
                Source::new(format!("recovery-{i}")),
            )
            .await
            .unwrap()
            .is_some()
        );
    }
    assert!(
        passkeys::put_enroll_challenge(
            &db,
            recovery.id,
            "localhost",
            json!({ "attempt": "too-many" }),
            Source::new("another-network"),
        )
        .await
        .unwrap()
        .is_none(),
        "rotating sources cannot evade the enrollment limit"
    );

    sqlx::query(
        "update auth.webauthn_challenges set expires_at = now() - interval '1 second' \
         where kind = 'sign_in'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(
        passkeys::reserve_sign_in(&db, "localhost", victim_source)
            .await
            .unwrap()
            .is_some()
    );
    let (expired_left,): (i64,) =
        sqlx::query_as("select count(*) from auth.webauthn_challenges where expires_at <= now()")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        expired_left,
        public_cap - 100,
        "request cleanup is bounded even after a large expiry wave"
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn concurrent_oidc_starts_preserve_admin_reauth_capacity(pool: PgPool) {
    let db = Db::from(pool.clone());
    auth::bootstrap_admin(&db, "admin", "device").await.unwrap();
    let Some(Identity::User { id: admin, .. }) = auth::identify(&db, "device").await.unwrap()
    else {
        panic!("admin wasn't created");
    };
    let mut tx = pool.begin().await.unwrap();
    let session = sessions::create(
        &mut tx,
        admin,
        "admin browser",
        "device",
        AuthMethod::DeviceCode,
        Lifetimes::default(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let public_cap = oidc::MAX_PENDING_LOGINS - oidc::RESERVED_PENDING_LOGINS;
    fill_public_oidc(&pool, public_cap - 10).await;
    let mut starts = Vec::new();
    for i in 0..32 {
        let db = db.clone();
        starts.push(tokio::spawn(async move {
            oidc::start(
                &db,
                &oidc_login(Purpose::SignIn, None, None),
                Source::new(format!("racer-{i}")),
            )
            .await
            .unwrap()
        }));
    }
    let mut admitted = 0;
    for start in starts {
        admitted += start.await.unwrap().is_some() as i64;
    }
    assert_eq!(admitted, 10);

    assert!(
        oidc::start(
            &db,
            &oidc_login(Purpose::Reauth, Some(admin), Some(session.id)),
            Source::new("same-network-as-attacker"),
        )
        .await
        .unwrap()
        .is_some(),
        "public exhaustion must not consume authenticated admin capacity"
    );
    for i in 1..oidc::MAX_PENDING_LOGINS_PER_ACCOUNT {
        assert!(
            oidc::start(
                &db,
                &oidc_login(Purpose::Reauth, Some(admin), Some(session.id)),
                Source::new(format!("admin-source-{i}")),
            )
            .await
            .unwrap()
            .is_some()
        );
    }
    assert!(
        oidc::start(
            &db,
            &oidc_login(Purpose::Reauth, Some(admin), Some(session.id)),
            Source::new("rotated-again"),
        )
        .await
        .unwrap()
        .is_none(),
        "rotating sources cannot evade the account limit"
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn passkey_source_limit_allows_a_legitimate_burst_and_other_sources(pool: PgPool) {
    let db = Db::from(pool.clone());
    let source = Source::new("office");
    for _ in 0..passkeys::MAX_PENDING_CHALLENGES_PER_SOURCE {
        assert!(
            passkeys::reserve_sign_in(&db, "localhost", source)
                .await
                .unwrap()
                .is_some()
        );
    }
    assert!(
        passkeys::reserve_sign_in(&db, "localhost", source)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        passkeys::reserve_sign_in(&db, "localhost", Source::new("home"))
            .await
            .unwrap()
            .is_some()
    );

    let (rows,): (i64,) =
        sqlx::query_as("select count(*) from auth.webauthn_challenges where expires_at > now()")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(rows, passkeys::MAX_PENDING_CHALLENGES_PER_SOURCE + 1);
    assert!(rows < passkeys::MAX_PENDING_CHALLENGES);
}
