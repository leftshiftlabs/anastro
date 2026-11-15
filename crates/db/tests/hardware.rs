//! Nodes' hardware reports (§2.4). Needs Postgres.

use anastro_db::hardware;
use anastro_db::{Db, PgPool};
use serde_json::json;

async fn events(pool: &PgPool, kind: &str) -> Vec<serde_json::Value> {
    sqlx::query_as::<_, (serde_json::Value,)>(
        "select payload from core.events where type = $1 order by id",
    )
    .bind(kind)
    .fetch_all(pool)
    .await
    .unwrap()
    .into_iter()
    .map(|r| r.0)
    .collect()
}

fn report(status: &str, taken: Option<&str>) -> serde_json::Value {
    json!({
        "node": "n1",
        "health": {"status": status, "reasons": ["nvme0n1: 2 media errors"]},
        "benchmark_status": {"state": "idle", "request": taken},
    })
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn publishes_reports_and_their_health_changes(pool: PgPool) {
    let db = Db::from(pool.clone());
    hardware::publish(&db, "n1", &report("ok", None))
        .await
        .unwrap();
    assert!(events(&pool, "node.hardware_health").await.is_empty());
    hardware::publish(&db, "n1", &report("ok", None))
        .await
        .unwrap();
    hardware::publish(&db, "n1", &report("warn", None))
        .await
        .unwrap();
    let ev = events(&pool, "node.hardware_health").await;
    assert_eq!(ev.len(), 1);
    assert_eq!(
        (ev[0]["from"].as_str(), ev[0]["to"].as_str()),
        (Some("ok"), Some("warn"))
    );
    // A node that's first heard of in trouble says so too.
    hardware::publish(&db, "n2", &report("failing", None))
        .await
        .unwrap();
    assert_eq!(events(&pool, "node.hardware_health").await.len(), 2);
    let rows = hardware::list(&db).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].report["health"]["status"], "warn");
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_request_clears_once_taken(pool: PgPool) {
    let db = Db::from(pool.clone());
    assert!(
        hardware::request_benchmark(&db, "n1", false, "user:x")
            .await
            .unwrap()
            .is_none(),
        "a node that never reported can't be asked"
    );
    hardware::publish(&db, "n1", &report("ok", None))
        .await
        .unwrap();
    let asked = hardware::request_benchmark(&db, "n1", true, "user:x")
        .await
        .unwrap()
        .unwrap();
    let at = asked.benchmark_requested_at.unwrap();
    assert!(asked.benchmark_force);
    assert_eq!(
        events(&pool, "node.benchmark_requested").await[0]["by"],
        "user:x"
    );
    // A report from before it was taken leaves it.
    hardware::publish(&db, "n1", &report("ok", Some("2000-01-01T00:00:00Z")))
        .await
        .unwrap();
    let row = hardware::get(&db, "n1").await.unwrap().unwrap();
    assert_eq!(row.benchmark_requested_at, Some(at));
    let taken = (at + time::Duration::milliseconds(1))
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    hardware::publish(&db, "n1", &report("ok", Some(&taken)))
        .await
        .unwrap();
    let row = hardware::get(&db, "n1").await.unwrap().unwrap();
    assert_eq!(row.benchmark_requested_at, None);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_hosts_node_and_its_request(pool: PgPool) {
    let db = Db::from(pool.clone());
    let id = uuid::Uuid::now_v7();
    sqlx::query(
        "insert into machines.hosts (id, node, endpoint_id, inventory, taints) \
         values ($1, 'w1', 'ep', '{}', '{}')",
    )
    .bind(id)
    .execute(&pool)
    .await
    .unwrap();
    let (node, requested, _) = hardware::for_host(&db, id).await.unwrap().unwrap();
    assert_eq!((node.as_str(), requested), ("w1", None));
    hardware::publish(&db, "w1", &report("ok", None))
        .await
        .unwrap();
    hardware::request_benchmark(&db, "w1", false, "user:x")
        .await
        .unwrap();
    let (_, requested, force) = hardware::for_host(&db, id).await.unwrap().unwrap();
    assert!(requested.is_some() && !force);
    assert!(
        hardware::for_host(&db, uuid::Uuid::now_v7())
            .await
            .unwrap()
            .is_none()
    );
}
