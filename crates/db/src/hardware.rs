//! Nodes' hardware reports (§2.4): published by whichever of a node's
//! services reaches the database, and benchmarks asked of them.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use time::OffsetDateTime;

use crate::{Db, emit_event};

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct NodeHardware {
    pub node: String,
    pub report: Value,
    pub reported_at: OffsetDateTime,
    pub benchmark_requested_at: Option<OffsetDateTime>,
    pub benchmark_force: bool,
}

macro_rules! select {
    () => {
        "select node, report, reported_at, benchmark_requested_at, benchmark_force \
         from machines.node_hardware"
    };
}

pub async fn list(db: &Db) -> Result<Vec<NodeHardware>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(concat!(select!(), " order by node"))
        .fetch_all(&mut *conn)
        .await
}

pub async fn get(db: &Db, node: &str) -> Result<Option<NodeHardware>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(concat!(select!(), " where node = $1"))
        .bind(node)
        .fetch_optional(&mut *conn)
        .await
}

/// Record `node`'s report. A change of health is an event
/// (`node.hardware_health`); a request the report shows taken is cleared.
pub async fn publish(db: &Db, node: &str, report: &Value) -> Result<(), sqlx::Error> {
    let status = report["health"]["status"]
        .as_str()
        .unwrap_or("unknown")
        .to_owned();
    let taken = report["benchmark_status"]["request"]
        .as_str()
        .and_then(|t| {
            OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339).ok()
        });
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let before: Option<(String,)> =
        sqlx::query_as("select status from machines.node_hardware where node = $1 for update")
            .bind(node)
            .fetch_optional(&mut *tx)
            .await?;
    sqlx::query(
        "insert into machines.node_hardware (node, report, status) values ($1, $2, $3) \
         on conflict (node) do update set report = $2, status = $3, reported_at = now(), \
         benchmark_requested_at = case when machines.node_hardware.benchmark_requested_at <= $4::timestamptz \
           then null else machines.node_hardware.benchmark_requested_at end",
    )
    .bind(node)
    .bind(report)
    .bind(&status)
    .bind(taken)
    .execute(&mut *tx)
    .await?;
    let from = before.map(|b| b.0);
    if from.as_deref().is_some_and(|f| f != status)
        || (from.is_none() && matches!(status.as_str(), "warn" | "failing"))
    {
        emit_event(
            &mut *tx,
            "node.hardware_health",
            &format!("node:{node}"),
            json!({ "from": from, "to": status, "reasons": report["health"]["reasons"] }),
        )
        .await?;
    }
    tx.commit().await
}

/// Ask `node` for a benchmark; `None` if it never reported.
pub async fn request_benchmark(
    db: &Db,
    node: &str,
    force: bool,
    by: &str,
) -> Result<Option<NodeHardware>, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let row: Option<NodeHardware> = sqlx::query_as(
        "update machines.node_hardware set benchmark_requested_at = now(), benchmark_force = $2 \
         where node = $1 returning node, report, reported_at, benchmark_requested_at, benchmark_force",
    )
    .bind(node)
    .bind(force)
    .fetch_optional(&mut *tx)
    .await?;
    if row.is_some() {
        emit_event(
            &mut *tx,
            "node.benchmark_requested",
            &format!("node:{node}"),
            json!({ "force": force, "by": by }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(row)
}

/// Publish the node's report from `report` and pass a benchmark asked of it
/// to `request`, which `machined` reads, until the process ends. Without
/// `node`, the one `machined` (root) named in the report.
pub async fn publish_loop(db: Db, node: Option<String>, report: PathBuf, request: PathBuf) {
    let mut last: Option<Vec<u8>> = None;
    let mut said = None::<String>;
    loop {
        if let Err(e) = publish_once(&db, node.as_deref(), &report, &request, &mut last).await {
            let e = e.to_string();
            if said.as_ref() != Some(&e) {
                tracing::warn!(node, error = e, "publishing the node's hardware report");
                said = Some(e);
            }
        }
        tokio::time::sleep(Duration::from_secs(15)).await;
    }
}

async fn publish_once(
    db: &Db,
    node: Option<&str>,
    report: &Path,
    request: &Path,
    last: &mut Option<Vec<u8>>,
) -> Result<(), sqlx::Error> {
    // No report yet, or no machined (development): nothing to publish.
    let Ok(bytes) = tokio::fs::read(report).await else {
        return Ok(());
    };
    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
        return Ok(());
    };
    let Some(node) = node.or(value["node"].as_str()) else {
        return Ok(());
    };
    if last.as_ref() != Some(&bytes) {
        publish(db, node, &value).await?;
        *last = Some(bytes);
    }
    if let Some(row) = get(db, node).await?
        && let Some(at) = row.benchmark_requested_at
    {
        pass_request(request, at, row.benchmark_force);
    }
    Ok(())
}

/// Write a benchmark request where `machined` reads it, unless it's there.
pub fn pass_request(path: &Path, at: OffsetDateTime, force: bool) {
    let text = json!({
        "requested_at": at.format(&time::format_description::well_known::Rfc3339).unwrap_or_default(),
        "force": force,
    })
    .to_string();
    if std::fs::read_to_string(path).ok().as_deref() == Some(text.as_str()) {
        return;
    }
    let tmp = path.with_extension("tmp");
    if let Err(e) = std::fs::write(&tmp, &text).and_then(|()| std::fs::rename(&tmp, path)) {
        tracing::warn!(path = %path.display(), error = %e, "passing a benchmark request on");
    }
}

/// A host's node, and the benchmark asked of it.
pub async fn for_host(
    db: &Db,
    host: uuid::Uuid,
) -> Result<Option<(String, Option<OffsetDateTime>, bool)>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select h.node, nh.benchmark_requested_at, coalesce(nh.benchmark_force, false) \
         from machines.hosts h left join machines.node_hardware nh on nh.node = h.node \
         where h.id = $1",
    )
    .bind(host)
    .fetch_optional(&mut *conn)
    .await
}
