//! Needs Postgres: `just db-up`, then DATABASE_URL (set by `just test`).

use anastro_db::auth::{self, Identity};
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
async fn devices_are_approved_by_key_and_revoked(pool: PgPool) {
    let db = Db::from(pool.clone());
    auth::bootstrap_admin(&db, "admin", "laptop").await.unwrap();
    let (user, _) = admin(auth::identify(&db, "laptop").await.unwrap());
    assert_eq!(auth::identify(&db, "phone").await.unwrap(), None);

    assert!(
        auth::enroll_device(&db, user, "phone", "my phone", None, false, &phone_info())
            .await
            .unwrap()
    );
    let devices = auth::list_devices(&db, user).await.unwrap();
    let phone = devices.iter().find(|d| d.endpoint_id == "phone").unwrap();
    assert_eq!(phone.info, phone_info(), "the approval's info carries over");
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
    assert_eq!(admin(auth::identify(&db, "phone").await.unwrap()).0, user);
    assert!(
        !auth::enroll_device(&db, user, "phone", "again", None, false, &none())
            .await
            .unwrap(),
        "a key is enrolled once"
    );

    let stranger = uuid::Uuid::now_v7();
    assert!(!auth::revoke_device(&db, stranger, "phone").await.unwrap());
    assert!(auth::revoke_device(&db, user, "phone").await.unwrap());
    assert!(!auth::revoke_device(&db, user, "phone").await.unwrap());
    assert_eq!(auth::identify(&db, "phone").await.unwrap(), None);
    assert_eq!(enrolled(&db).await, ["laptop"]);
    assert!(
        !auth::enroll_device(&db, user, "phone", "again", None, false, &none())
            .await
            .unwrap(),
        "a revoked key stays revoked; the device makes a new one"
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn node_keys_cannot_become_devices(pool: PgPool) {
    let db = Db::from(pool.clone());
    auth::register_node(&db, "cp1", "node-a").await.unwrap();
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
