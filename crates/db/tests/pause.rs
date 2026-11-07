//! The pause/repoint protocol (§6.2). Needs Postgres, as `auth.rs` does.

use std::time::Duration;

use anastro_db::control::{self, Client};
use anastro_db::{Db, PgPool};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::task::JoinHandle;

const BLOCKED: Duration = Duration::from_millis(200);

async fn backend(db: &Db) -> i32 {
    let mut conn = db.read().await.unwrap();
    let (pid,): (i32,) = sqlx::query_as("select pg_backend_pid()")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    pid
}

fn insert(db: &Db) -> JoinHandle<Result<i64, sqlx::Error>> {
    let db = db.clone();
    tokio::spawn(async move {
        let mut conn = db.write().await?;
        anastro_db::emit_event(&mut *conn, "test", "pause", serde_json::json!({})).await
    })
}

async fn still_waiting<T>(task: &mut JoinHandle<T>) -> bool {
    tokio::time::timeout(BLOCKED, task).await.is_err()
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_pause_waits_for_writes_in_flight_and_holds_new_ones(pool: PgPool) {
    let db = Db::from(pool);
    let mut conn = db.write().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    anastro_db::emit_event(&mut *tx, "test", "in-flight", serde_json::json!({}))
        .await
        .unwrap();

    let mut pausing = tokio::spawn({
        let db = db.clone();
        async move { db.pause().await }
    });
    assert!(
        still_waiting(&mut pausing).await,
        "paused over a transaction"
    );
    // Nothing new starts once a pause is waiting.
    let mut write = insert(&db);
    assert!(still_waiting(&mut write).await);
    tx.commit().await.unwrap();
    drop(conn);
    let pause = pausing.await.unwrap().unwrap();

    assert!(still_waiting(&mut write).await, "wrote while paused");
    // Reads go on.
    tokio::time::timeout(BLOCKED, backend(&db)).await.unwrap();
    drop(pause);
    write.await.unwrap().unwrap();
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn hold_closes_connections_and_repoint_lets_reads_go_on(pool: PgPool) {
    let db = Db::from(pool);
    let before = backend(&db).await;
    let mut pause = db.pause().await.unwrap();
    pause.hold().await.unwrap();
    assert_eq!(db.pool().num_idle(), 0);

    let mut read = tokio::spawn({
        let db = db.clone();
        async move { backend(&db).await }
    });
    assert!(still_waiting(&mut read).await, "read while held");
    pause.repoint(None).await.unwrap();
    assert_ne!(read.await.unwrap(), before, "kept a connection from before");

    // Writes stay paused until the pause goes.
    let mut write = insert(&db);
    assert!(still_waiting(&mut write).await);
    drop(pause);
    write.await.unwrap().unwrap();
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn the_control_socket_pauses_until_resume_or_close(pool: PgPool) {
    let db = Db::from(pool);
    let (ours, theirs) = UnixStream::pair().unwrap();
    tokio::spawn(control::handle(ours, db.clone()));
    let mut client = Client::new(theirs);

    client.pause().await.unwrap();
    let mut write = insert(&db);
    assert!(still_waiting(&mut write).await);
    client.resume().await.unwrap();
    write.await.unwrap().unwrap();

    client.pause().await.unwrap();
    client.hold().await.unwrap();
    client.repoint(None).await.unwrap();
    let mut write = insert(&db);
    assert!(still_waiting(&mut write).await);
    // A machined gone mid-cutover leaves nothing waiting.
    drop(client);
    write.await.unwrap().unwrap();

    let (ours, mut theirs) = UnixStream::pair().unwrap();
    tokio::spawn(control::handle(ours, db.clone()));
    theirs.write_all(b"stop\n").await.unwrap();
    let mut reply = String::new();
    BufReader::new(&mut theirs)
        .read_line(&mut reply)
        .await
        .unwrap();
    assert_eq!(reply, "error: unknown request \"stop\"\n");
}
