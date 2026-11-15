use anastro_db::mcp::{self, Server};
use anastro_db::{Db, PgPool};
use serde_json::json;
use time::OffsetDateTime;
use uuid::Uuid;

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn add_returns_postgres_timestamp_precision(pool: PgPool) {
    let db = Db::from(pool.clone());
    let org = Uuid::now_v7();
    sqlx::query("insert into auth.orgs (id, name) values ($1, 'acme')")
        .bind(org)
        .execute(&pool)
        .await
        .unwrap();

    let id = Uuid::now_v7();
    let created_at = OffsetDateTime::from_unix_timestamp_nanos(1_800_000_000_123_456_789).unwrap();
    let server = Server {
        id,
        org_id: org,
        name: "docs".into(),
        url: "https://mcp.example.com".into(),
        auth: "none".into(),
        projects: Vec::new(),
        wrapped_dek: vec![1],
        ciphertext: vec![2],
        probe: json!({}),
        created_by: None,
        created_at,
    };

    let added = mcp::add_server(&db, &server).await.unwrap().unwrap();
    assert_eq!(added.created_at.nanosecond(), 123_456_000);
    assert_eq!(
        mcp::server(&db, id).await.unwrap().unwrap().created_at,
        added.created_at
    );
}
