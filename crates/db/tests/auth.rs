//! Needs Postgres: `just db-up`, then DATABASE_URL (set by `just test`).

use anastro_db::admission::Source;
use anastro_db::auth::{self, Approve, Identity, LoginStatus, StartLogin};
use anastro_db::{Db, PgPool};
use time::{Duration, OffsetDateTime};

async fn enrolled(db: &Db) -> Vec<String> {
    auth::identities(db).await.unwrap().into_keys().collect()
}

fn none() -> serde_json::Value {
    serde_json::json!({})
}

fn phone_info() -> serde_json::Value {
    serde_json::json!({ "kind": "phone", "os": "ios", "model": "iPhone17,1" })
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
    let db = Db::from(pool.clone());
    assert!(auth::bootstrap_admin(&db, "admin", "dev-1").await.unwrap());
    assert!(!auth::bootstrap_admin(&db, "other", "dev-2").await.unwrap());

    let (_, role) = admin(auth::identify(&db, "dev-1").await.unwrap());
    assert_eq!(role.as_deref(), Some("cluster:admin"));
    assert_eq!(auth::identify(&db, "dev-2").await.unwrap(), None);
    assert_eq!(enrolled(&db).await, ["dev-1"]);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn nodes_register_and_rekey(pool: PgPool) {
    let db = Db::from(pool.clone());
    auth::register_node(&db, "cp1", "node-a").await.unwrap();
    auth::register_node(&db, "cp1", "node-a").await.unwrap();
    assert_eq!(
        auth::identify(&db, "node-a").await.unwrap(),
        Some(Identity::Node { name: "cp1".into() })
    );
    auth::register_node(&db, "cp1", "node-b").await.unwrap();
    assert_eq!(auth::identify(&db, "node-a").await.unwrap(), None);
    assert_eq!(enrolled(&db).await, ["node-b"]);
    let (events,): (i64,) =
        sqlx::query_as("select count(*) from core.events where type = 'node.registered'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(events, 2, "re-registering the same key is a no-op");
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn device_login_approve_and_revoke(pool: PgPool) {
    let db = Db::from(pool.clone());
    auth::bootstrap_admin(&db, "admin", "laptop").await.unwrap();
    let (user, _) = admin(auth::identify(&db, "laptop").await.unwrap());

    let StartLogin::Started { id, code, .. } =
        auth::start_device_login(&db, "phone", "my phone", &phone_info(), Source::new("test"))
            .await
            .unwrap()
    else {
        panic!("login not started");
    };
    assert_eq!(
        auth::device_login_status(&db, id).await.unwrap(),
        LoginStatus::Pending
    );
    assert_eq!(auth::identify(&db, "phone").await.unwrap(), None);

    assert_eq!(
        auth::approve_device_login(&db, "ZZZ-ZZZ", user, None)
            .await
            .unwrap(),
        Approve::NotFound
    );
    assert_eq!(
        auth::approve_device_login(&db, &code.to_lowercase(), user, None)
            .await
            .unwrap(),
        Approve::Approved {
            endpoint_id: "phone".into(),
            name: "my phone".into(),
            info: phone_info(),
        }
    );
    let devices = auth::list_devices(&db, user).await.unwrap();
    let phone = devices.iter().find(|d| d.endpoint_id == "phone").unwrap();
    assert_eq!(phone.info, phone_info(), "the login's info carries over");
    let laptop = devices.iter().find(|d| d.endpoint_id == "laptop").unwrap();
    assert_eq!(laptop.info, none());

    let newer = serde_json::json!({ "kind": "phone", "os": "ios", "os_version": "26.2" });
    assert!(
        auth::update_device_info(&db, user, "phone", &newer)
            .await
            .unwrap()
    );
    assert!(
        !auth::update_device_info(&db, uuid::Uuid::now_v7(), "phone", &newer)
            .await
            .unwrap(),
        "only its user's"
    );
    let devices = auth::list_devices(&db, user).await.unwrap();
    assert_eq!(
        devices
            .iter()
            .find(|d| d.endpoint_id == "phone")
            .unwrap()
            .info,
        newer
    );
    assert_eq!(
        auth::approve_device_login(&db, &code, user, None)
            .await
            .unwrap(),
        Approve::NotFound,
        "codes are single-use"
    );
    assert_eq!(
        auth::device_login_status(&db, id).await.unwrap(),
        LoginStatus::Approved
    );
    assert_eq!(admin(auth::identify(&db, "phone").await.unwrap()).0, user);
    assert_eq!(
        auth::start_device_login(&db, "phone", "again", &none(), Source::new("test"))
            .await
            .unwrap(),
        StartLogin::AlreadyEnrolled
    );

    let stranger = uuid::Uuid::now_v7();
    assert!(!auth::revoke_device(&db, stranger, "phone").await.unwrap());
    assert!(auth::revoke_device(&db, user, "phone").await.unwrap());
    assert!(!auth::revoke_device(&db, user, "phone").await.unwrap());
    assert_eq!(auth::identify(&db, "phone").await.unwrap(), None);
    assert_eq!(enrolled(&db).await, ["laptop"]);
    assert_eq!(
        auth::start_device_login(&db, "phone", "again", &none(), Source::new("test"))
            .await
            .unwrap(),
        StartLogin::AlreadyEnrolled,
        "a revoked key stays revoked; the device makes a new one"
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn node_keys_cannot_become_devices(pool: PgPool) {
    let db = Db::from(pool.clone());
    auth::register_node(&db, "cp1", "node-a").await.unwrap();
    assert_eq!(
        auth::start_device_login(&db, "node-a", "sneaky", &none(), Source::new("test"))
            .await
            .unwrap(),
        StartLogin::AlreadyEnrolled
    );
    assert!(!auth::bootstrap_admin(&db, "admin", "node-a").await.unwrap());
    let (users,): (i64,) = sqlx::query_as("select count(*) from auth.users")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(users, 0);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn expired_devices_and_disabled_users_are_inactive(pool: PgPool) {
    let db = Db::from(pool.clone());
    auth::bootstrap_admin(&db, "admin", "laptop").await.unwrap();
    let (user, _) = admin(auth::identify(&db, "laptop").await.unwrap());
    let mut tx = pool.begin().await.unwrap();
    let past = OffsetDateTime::now_utc() - Duration::minutes(1);
    assert!(
        auth::add_device(&mut tx, user, "old", "old", Some(past))
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    assert_eq!(auth::identify(&db, "old").await.unwrap(), None);

    sqlx::query("update auth.users set disabled_at = now() where id = $1")
        .bind(user)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(auth::identify(&db, "laptop").await.unwrap(), None);
    assert!(enrolled(&db).await.is_empty());
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn pending_logins_are_capped(pool: PgPool) {
    let db = Db::from(pool.clone());
    let mut starts = Vec::new();
    for i in 0..auth::MAX_PENDING_LOGINS + 20 {
        let db = db.clone();
        starts.push(tokio::spawn(async move {
            auth::start_device_login(
                &db,
                &format!("dev-{i}"),
                "d",
                &none(),
                Source::new(format!("source-{i}")),
            )
            .await
            .unwrap()
        }));
    }
    let mut admitted = 0;
    for start in starts {
        admitted += matches!(start.await.unwrap(), StartLogin::Started { .. }) as i64;
    }
    assert_eq!(admitted, auth::MAX_PENDING_LOGINS);
    let (stored,): (i64,) = sqlx::query_as(
        "select count(*) from auth.device_logins where approved_at is null and expires_at > now()",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored, auth::MAX_PENDING_LOGINS);

    sqlx::query("update auth.device_logins set expires_at = now() - interval '1 second'")
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        auth::start_device_login(&db, "one-more", "d", &none(), Source::new("last"))
            .await
            .unwrap(),
        StartLogin::Started { .. }
    ));
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn device_login_source_and_identifier_limits_allow_other_clients(pool: PgPool) {
    let db = Db::from(pool);
    let source = Source::new("office");
    for i in 0..auth::MAX_PENDING_LOGINS_PER_SOURCE {
        assert!(matches!(
            auth::start_device_login(&db, &format!("office-{i}"), "d", &none(), source)
                .await
                .unwrap(),
            StartLogin::Started { .. }
        ));
    }
    assert_eq!(
        auth::start_device_login(&db, "office-extra", "d", &none(), source)
            .await
            .unwrap(),
        StartLogin::TooMany
    );
    assert!(matches!(
        auth::start_device_login(&db, "home", "d", &none(), Source::new("home"))
            .await
            .unwrap(),
        StartLogin::Started { .. }
    ));

    assert!(matches!(
        auth::start_device_login(&db, "repeated", "d", &none(), Source::new("a"))
            .await
            .unwrap(),
        StartLogin::Started { .. }
    ));
    assert!(matches!(
        auth::start_device_login(&db, "repeated", "d", &none(), Source::new("b"))
            .await
            .unwrap(),
        StartLogin::Started { .. }
    ));
    assert_eq!(
        auth::start_device_login(&db, "repeated", "d", &none(), Source::new("c"))
            .await
            .unwrap(),
        StartLogin::TooMany
    );
}
