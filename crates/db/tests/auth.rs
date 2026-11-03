//! Needs Postgres: `just db-up`, then DATABASE_URL (set by `just test`).

use anastro_db::PgPool;
use anastro_db::auth::{self, Approve, Identity, LoginStatus, StartLogin};
use time::{Duration, OffsetDateTime};

async fn enrolled(pool: &PgPool) -> Vec<String> {
    auth::identities(pool).await.unwrap().into_keys().collect()
}

fn admin(identity: Option<Identity>) -> (uuid::Uuid, Option<String>) {
    match identity {
        Some(Identity::User {
            id, cluster_role, ..
        }) => (id, cluster_role),
        other => panic!("expected a user, got {other:?}"),
    }
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn bootstrap_creates_one_admin_once(pool: PgPool) {
    assert!(
        auth::bootstrap_admin(&pool, "admin", "dev-1")
            .await
            .unwrap()
    );
    assert!(
        !auth::bootstrap_admin(&pool, "other", "dev-2")
            .await
            .unwrap()
    );

    let (_, role) = admin(auth::identify(&pool, "dev-1").await.unwrap());
    assert_eq!(role.as_deref(), Some("cluster:admin"));
    assert_eq!(auth::identify(&pool, "dev-2").await.unwrap(), None);
    assert_eq!(enrolled(&pool).await, ["dev-1"]);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn nodes_register_and_rekey(pool: PgPool) {
    auth::register_node(&pool, "cp1", "node-a").await.unwrap();
    auth::register_node(&pool, "cp1", "node-a").await.unwrap();
    assert_eq!(
        auth::identify(&pool, "node-a").await.unwrap(),
        Some(Identity::Node { name: "cp1".into() })
    );
    auth::register_node(&pool, "cp1", "node-b").await.unwrap();
    assert_eq!(auth::identify(&pool, "node-a").await.unwrap(), None);
    assert_eq!(enrolled(&pool).await, ["node-b"]);
    let (events,): (i64,) =
        sqlx::query_as("select count(*) from core.events where type = 'node.registered'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(events, 2, "re-registering the same key is a no-op");
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn device_login_approve_and_revoke(pool: PgPool) {
    auth::bootstrap_admin(&pool, "admin", "laptop")
        .await
        .unwrap();
    let (user, _) = admin(auth::identify(&pool, "laptop").await.unwrap());

    let StartLogin::Started { id, code, .. } = auth::start_device_login(&pool, "phone", "my phone")
        .await
        .unwrap()
    else {
        panic!("login not started");
    };
    assert_eq!(
        auth::device_login_status(&pool, id).await.unwrap(),
        LoginStatus::Pending
    );
    assert_eq!(auth::identify(&pool, "phone").await.unwrap(), None);

    assert_eq!(
        auth::approve_device_login(&pool, "ZZZ-ZZZ", user, None)
            .await
            .unwrap(),
        Approve::NotFound
    );
    assert_eq!(
        auth::approve_device_login(&pool, &code.to_lowercase(), user, None)
            .await
            .unwrap(),
        Approve::Approved {
            endpoint_id: "phone".into(),
            name: "my phone".into()
        }
    );
    assert_eq!(
        auth::approve_device_login(&pool, &code, user, None)
            .await
            .unwrap(),
        Approve::NotFound,
        "codes are single-use"
    );
    assert_eq!(
        auth::device_login_status(&pool, id).await.unwrap(),
        LoginStatus::Approved
    );
    assert_eq!(admin(auth::identify(&pool, "phone").await.unwrap()).0, user);
    assert_eq!(
        auth::start_device_login(&pool, "phone", "again")
            .await
            .unwrap(),
        StartLogin::AlreadyEnrolled
    );

    let stranger = uuid::Uuid::now_v7();
    assert!(!auth::revoke_device(&pool, stranger, "phone").await.unwrap());
    assert!(auth::revoke_device(&pool, user, "phone").await.unwrap());
    assert!(!auth::revoke_device(&pool, user, "phone").await.unwrap());
    assert_eq!(auth::identify(&pool, "phone").await.unwrap(), None);
    assert_eq!(enrolled(&pool).await, ["laptop"]);
    assert_eq!(
        auth::start_device_login(&pool, "phone", "again")
            .await
            .unwrap(),
        StartLogin::AlreadyEnrolled,
        "a revoked key stays revoked; the device makes a new one"
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn node_keys_cannot_become_devices(pool: PgPool) {
    auth::register_node(&pool, "cp1", "node-a").await.unwrap();
    assert_eq!(
        auth::start_device_login(&pool, "node-a", "sneaky")
            .await
            .unwrap(),
        StartLogin::AlreadyEnrolled
    );
    assert!(
        !auth::bootstrap_admin(&pool, "admin", "node-a")
            .await
            .unwrap()
    );
    let (users,): (i64,) = sqlx::query_as("select count(*) from auth.users")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(users, 0);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn expired_devices_and_disabled_users_are_inactive(pool: PgPool) {
    auth::bootstrap_admin(&pool, "admin", "laptop")
        .await
        .unwrap();
    let (user, _) = admin(auth::identify(&pool, "laptop").await.unwrap());
    let mut tx = pool.begin().await.unwrap();
    let past = OffsetDateTime::now_utc() - Duration::minutes(1);
    assert!(
        auth::add_device(&mut tx, user, "old", "old", Some(past))
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    assert_eq!(auth::identify(&pool, "old").await.unwrap(), None);

    sqlx::query("update auth.users set disabled_at = now() where id = $1")
        .bind(user)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(auth::identify(&pool, "laptop").await.unwrap(), None);
    assert!(enrolled(&pool).await.is_empty());
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn pending_logins_are_capped(pool: PgPool) {
    for i in 0..auth::MAX_PENDING_LOGINS {
        assert!(matches!(
            auth::start_device_login(&pool, &format!("dev-{i}"), "d")
                .await
                .unwrap(),
            StartLogin::Started { .. }
        ));
    }
    assert_eq!(
        auth::start_device_login(&pool, "one-more", "d")
            .await
            .unwrap(),
        StartLogin::TooMany
    );
    sqlx::query("update auth.device_logins set expires_at = now() - interval '1 second'")
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        auth::start_device_login(&pool, "one-more", "d")
            .await
            .unwrap(),
        StartLogin::Started { .. }
    ));
}
