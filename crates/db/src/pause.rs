//! Pausing a client's writes, and repointing it, while the server behind its
//! DSN moves (§6.2). Every query takes its connection through [`Db::read`] or
//! [`Db::write`], which wait while a [`Pause`] holds them.

use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sqlx::pool::PoolConnection;
use sqlx::postgres::PgConnection;
use sqlx::{PgPool, Postgres, Transaction};
use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock};

use crate::Target;

/// Longest a query waits out a pause before it fails.
pub const MAX_WAIT: Duration = Duration::from_secs(30);
/// Longest a pause waits for the transactions, or queries, in flight.
const DRAIN: Duration = Duration::from_secs(10);

/// A Postgres pool whose writes, and at times reads, can be paused.
#[derive(Clone)]
pub struct Db {
    pool: PgPool,
    shared: Arc<Shared>,
}

struct Shared {
    /// Write connections hold it shared; a pause holds it exclusively.
    writes: Arc<RwLock<()>>,
    /// The same for reads, held only while the server moves.
    reads: Arc<RwLock<()>>,
    password: Option<String>,
    /// Where the pool connects, for following a primary and for a repoint.
    target: Mutex<Option<Target>>,
}

impl From<PgPool> for Db {
    fn from(pool: PgPool) -> Self {
        Self::new(pool, None, None)
    }
}

impl Db {
    pub(crate) fn new(pool: PgPool, target: Option<Target>, password: Option<String>) -> Self {
        Self {
            pool,
            shared: Arc::new(Shared {
                writes: Arc::default(),
                reads: Arc::default(),
                password,
                target: Mutex::new(target),
            }),
        }
    }

    /// The pool itself, past any pause: migrations, probes and tests.
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    pub(crate) fn target(&self) -> Option<Target> {
        self.shared.target.lock().expect("target lock").clone()
    }

    /// A connection for queries that only read. Waits while the server moves.
    pub async fn read(&self) -> Result<Conn, sqlx::Error> {
        let guard = wait(&self.shared.reads).await?;
        Ok(Conn {
            conn: self.pool.acquire().await?,
            _guard: guard,
        })
    }

    /// A connection for writes. Waits while writes are paused; a pause waits
    /// for it to be dropped.
    pub async fn write(&self) -> Result<Conn, sqlx::Error> {
        let guard = wait(&self.shared.writes).await?;
        Ok(Conn {
            conn: self.pool.acquire().await?,
            _guard: guard,
        })
    }

    /// Pause writes, once the write connections out come back. New ones wait
    /// until the pause is dropped (or fail after [`MAX_WAIT`]); reads go on.
    pub async fn pause(&self) -> Result<Pause, sqlx::Error> {
        let writes = drain(&self.shared.writes, "write transactions").await?;
        Ok(Pause {
            db: self.clone(),
            _writes: writes,
            reads: None,
        })
    }

    async fn close_idle(&self) {
        while let Some(conn) = self.pool.try_acquire() {
            conn.close().await.ok();
        }
    }
}

async fn wait(lock: &Arc<RwLock<()>>) -> Result<OwnedRwLockReadGuard<()>, sqlx::Error> {
    tokio::time::timeout(MAX_WAIT, lock.clone().read_owned())
        .await
        .map_err(|_| sqlx::Error::PoolTimedOut)
}

async fn drain(
    lock: &Arc<RwLock<()>>,
    what: &str,
) -> Result<OwnedRwLockWriteGuard<()>, sqlx::Error> {
    tokio::time::timeout(DRAIN, lock.clone().write_owned())
        .await
        .map_err(|_| {
            sqlx::Error::Protocol(format!("{what} still running after {}s", DRAIN.as_secs()))
        })
}

/// A pooled connection taken past the pause. Drop it as soon as you're done:
/// a pause waits for it.
pub struct Conn {
    conn: PoolConnection<Postgres>,
    _guard: OwnedRwLockReadGuard<()>,
}

impl Conn {
    pub async fn begin(&mut self) -> Result<Transaction<'_, Postgres>, sqlx::Error> {
        sqlx::Connection::begin(&mut *self.conn).await
    }
}

impl Deref for Conn {
    type Target = PgConnection;
    fn deref(&self) -> &PgConnection {
        &self.conn
    }
}

impl DerefMut for Conn {
    fn deref_mut(&mut self) -> &mut PgConnection {
        &mut self.conn
    }
}

/// Writes wait while this lives; dropping it resumes them, and reads.
pub struct Pause {
    db: Db,
    _writes: OwnedRwLockWriteGuard<()>,
    reads: Option<OwnedRwLockWriteGuard<()>>,
}

impl Pause {
    /// Hold reads too, once the queries running finish, and close the pool's
    /// connections: the server is about to move.
    pub async fn hold(&mut self) -> Result<(), sqlx::Error> {
        if self.reads.is_none() {
            self.reads = Some(drain(&self.db.shared.reads, "queries").await?);
        }
        self.db.close_idle().await;
        Ok(())
    }

    /// Reconnect, to `url` if given (else to the same DSN, whose server
    /// moved), and let reads go on. Writes stay paused.
    pub async fn repoint(&mut self, url: Option<&str>) -> Result<(), sqlx::Error> {
        self.hold().await?;
        if let Some(url) = url {
            let target = Target::parse(url)?.with_password(self.db.shared.password.as_deref());
            let primary = target.find().await?;
            self.db.pool.set_connect_options(primary);
            *self.db.shared.target.lock().expect("target lock") = Some(target);
        }
        self.reads = None;
        Ok(())
    }
}
