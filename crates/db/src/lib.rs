//! Postgres access shared by every `anastrod` role (§6).

pub mod api_keys;
pub mod auth;
pub mod boards;
pub mod control;
pub mod enrollments;
pub mod hardware;
pub mod inference;
pub mod integrations;
pub mod leader;
pub mod limit_recovery;
pub mod linear;
pub mod machines;
pub mod mcp;
pub mod notes;
pub mod notices;
pub mod object_quota;
pub mod orgs;
mod pause;
pub mod pull_requests;
pub mod push;
pub mod secrets;
pub mod sources;
pub mod threads;
pub mod triggers;

use std::time::Duration;

pub use pause::{Conn, Db, Pause};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{ConnectOptions, Connection};
pub use sqlx::{Error, PgPool};

pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const FOLLOW_INTERVAL: Duration = Duration::from_secs(2);

/// Connect to Postgres. Accepts libpq-style multi-host URLs
/// (`postgres://u@cp1:5432,cp2:5432/db?target_session_attrs=read-write`, §6.2):
/// the first server that satisfies `target_session_attrs` wins, and with
/// `read-write` a background task repoints the pool after a failover.
pub async fn connect(url: &str, password: Option<&str>) -> Result<Db, sqlx::Error> {
    let target = Target::parse(url)?.with_password(password);
    let primary = target.find().await?;
    let mut opts = PgPoolOptions::new()
        .max_connections(16)
        .acquire_timeout(Duration::from_secs(5));
    if target.read_write {
        opts = opts.after_connect(|conn, _| {
            Box::pin(async move {
                if in_recovery(conn).await? {
                    return Err(sqlx::Error::Configuration(
                        "connected to a standby; waiting for the primary".into(),
                    ));
                }
                Ok(())
            })
        });
    }
    let pool = opts.connect_with(primary).await?;
    let db = Db::new(pool, Some(target), password.map(str::to_owned));
    tokio::spawn(follow_primary(db.clone()));
    Ok(db)
}

/// A database setting `machined` puts on each database while a major upgrade
/// replicates it (§6.5): `anastro.migrations = 'frozen'`. Logical replication
/// carries no DDL, so a migration would leave the two majors' schemas apart.
pub const MIGRATIONS_SETTING: &str = "anastro.migrations";
/// Held while migrating. `machined` takes it once it has frozen migrations,
/// to wait out one under way.
pub const MIGRATION_LOCK: i64 = 0x616e_6173_7472_6f00;

/// Run pending migrations, unless a major upgrade has frozen them: then none
/// runs. Returns whether the schema is current: false while migrations wait
/// for the upgrade to end. sqlx holds a Postgres advisory lock while
/// migrating, so concurrent `apid` instances are safe (§6.4).
pub async fn migrate(db: &Db) -> Result<bool, sqlx::migrate::MigrateError> {
    let mut conn = db.pool().acquire().await?;
    sqlx::query("select pg_advisory_lock($1)")
        .bind(MIGRATION_LOCK)
        .execute(&mut *conn)
        .await?;
    let result = async {
        if frozen(&mut conn).await? {
            return Ok(!pending(&mut conn).await);
        }
        // `run` on a borrowed connection can't be spawned: sqlx's "Acquire
        // is not general enough".
        MIGRATOR
            .run_direct(None, &mut *conn, false)
            .await
            .map(|()| true)
    }
    .await;
    sqlx::query("select pg_advisory_unlock($1)")
        .bind(MIGRATION_LOCK)
        .execute(&mut *conn)
        .await
        .ok();
    result
}

async fn frozen(conn: &mut sqlx::PgConnection) -> Result<bool, sqlx::Error> {
    // The catalog, not current_setting: a session keeps the settings it
    // started with.
    let (frozen,): (bool,) = sqlx::query_as(
        "select exists (select from pg_db_role_setting s join pg_database d on d.oid = s.setdatabase \
         where d.datname = current_database() and s.setrole = 0 and $1 = any(s.setconfig))",
    )
    .bind(format!("{MIGRATIONS_SETTING}=frozen"))
    .fetch_one(conn)
    .await?;
    Ok(frozen)
}

/// Whether a migration isn't applied yet. Reads the table only: creating it
/// would be DDL.
async fn pending(conn: &mut sqlx::PgConnection) -> bool {
    let applied: Vec<i64> =
        sqlx::query_scalar("select version from _sqlx_migrations where success")
            .fetch_all(conn)
            .await
            .unwrap_or_default();
    MIGRATOR
        .iter()
        .filter(|m| !m.migration_type.is_down_migration())
        .any(|m| !applied.contains(&m.version))
}

pub async fn ping(db: &Db) -> bool {
    match db.read().await {
        Ok(mut conn) => sqlx::query("select 1").execute(&mut *conn).await.is_ok(),
        Err(_) => false,
    }
}

/// Append an event (§6.7). Call inside the same transaction as the state change.
pub async fn emit_event<'c, E>(
    exec: E,
    type_: &str,
    subject: &str,
    payload: serde_json::Value,
) -> Result<i64, sqlx::Error>
where
    E: sqlx::PgExecutor<'c>,
{
    let id: (i64,) = sqlx::query_as(
        "insert into core.events (type, subject, payload) values ($1, $2, $3) returning id",
    )
    .bind(type_)
    .bind(subject)
    .bind(payload)
    .fetch_one(exec)
    .await?;
    tracing::debug!(id = id.0, type_, subject, "event");
    Ok(id.0)
}

#[derive(Debug, Clone)]
struct Target {
    hosts: Vec<PgConnectOptions>,
    read_write: bool,
}

impl Target {
    fn parse(url: &str) -> Result<Self, sqlx::Error> {
        let bad = || sqlx::Error::Configuration(format!("invalid postgres url {url:?}").into());
        let (scheme, rest) = url.split_once("://").ok_or_else(bad)?;
        let end = rest.find(['/', '?']).unwrap_or(rest.len());
        let (authority, tail) = rest.split_at(end);
        let (userinfo, hosts) = match authority.rsplit_once('@') {
            Some((u, h)) => (format!("{u}@"), h),
            None => (String::new(), authority),
        };
        let (path, query) = tail.split_once('?').unwrap_or((tail, ""));

        let mut read_write = false;
        let mut params = Vec::new();
        for kv in query.split('&').filter(|kv| !kv.is_empty()) {
            match kv.split_once('=') {
                Some(("target_session_attrs", v)) => match v {
                    "read-write" => read_write = true,
                    "any" => read_write = false,
                    _ => {
                        return Err(sqlx::Error::Configuration(
                            format!("unsupported target_session_attrs={v}").into(),
                        ));
                    }
                },
                _ => params.push(kv),
            }
        }
        let query = if params.is_empty() {
            String::new()
        } else {
            format!("?{}", params.join("&"))
        };

        let hosts = hosts
            .split(',')
            .map(|h| format!("{scheme}://{userinfo}{h}{path}{query}").parse())
            .collect::<Result<Vec<PgConnectOptions>, _>>()?;
        Ok(Self { hosts, read_write })
    }

    fn with_password(mut self, password: Option<&str>) -> Self {
        if let Some(pw) = password {
            self.hosts = self.hosts.into_iter().map(|o| o.password(pw)).collect();
        }
        self
    }

    async fn find(&self) -> Result<PgConnectOptions, sqlx::Error> {
        let mut errors = Vec::new();
        for opts in &self.hosts {
            match tokio::time::timeout(PROBE_TIMEOUT, probe(opts)).await {
                Ok(Ok(standby)) if !(self.read_write && standby) => return Ok(opts.clone()),
                Ok(Ok(_)) => errors.push(format!("{}: standby", opts.get_host())),
                Ok(Err(e)) => errors.push(format!("{}: {e}", opts.get_host())),
                Err(_) => errors.push(format!("{}: timed out", opts.get_host())),
            }
        }
        Err(sqlx::Error::Configuration(
            format!("no usable postgres server ({})", errors.join("; ")).into(),
        ))
    }
}

async fn probe(opts: &PgConnectOptions) -> Result<bool, sqlx::Error> {
    let mut conn = opts.connect().await?;
    let standby = in_recovery(&mut conn).await?;
    conn.close().await.ok();
    Ok(standby)
}

async fn in_recovery(conn: &mut sqlx::PgConnection) -> Result<bool, sqlx::Error> {
    let (r,): (bool,) = sqlx::query_as("select pg_is_in_recovery()")
        .fetch_one(conn)
        .await?;
    Ok(r)
}

/// Patroni may promote another node at any time; keep new pool connections
/// pointed at whichever host is currently the read-write primary.
async fn follow_primary(db: Db) {
    let pool = db.pool();
    let mut interval = tokio::time::interval(FOLLOW_INTERVAL);
    while !pool.is_closed() {
        interval.tick().await;
        let Some(target) = db.target().filter(|t| t.read_write && t.hosts.len() > 1) else {
            continue;
        };
        let healthy = tokio::time::timeout(PROBE_TIMEOUT, async {
            let mut conn = pool.acquire().await?;
            in_recovery(&mut conn).await
        })
        .await;
        if matches!(healthy, Ok(Ok(false))) {
            continue;
        }
        match target.find().await {
            Ok(primary) => {
                if primary.get_host() != pool.connect_options().get_host() {
                    tracing::warn!(host = primary.get_host(), "postgres primary moved");
                    pool.set_connect_options(primary);
                }
            }
            Err(e) => tracing::warn!(error = %e, "no postgres primary"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_multi_host_urls() {
        let t = Target::parse(
            "postgres://anastro@10.0.0.1:5432,10.0.0.2:5433/anastro?target_session_attrs=read-write&sslmode=require&application_name=apid",
        )
        .unwrap();
        assert!(t.read_write);
        for o in &t.hosts {
            assert!(matches!(
                o.get_ssl_mode(),
                sqlx::postgres::PgSslMode::Require
            ));
        }
        let hosts: Vec<_> = t
            .hosts
            .iter()
            .map(|o| {
                (
                    o.get_host().to_string(),
                    o.get_port(),
                    o.get_username().to_string(),
                )
            })
            .collect();
        assert_eq!(
            hosts,
            [
                ("10.0.0.1".into(), 5432, "anastro".into()),
                ("10.0.0.2".into(), 5433, "anastro".into())
            ]
        );
        assert_eq!(t.hosts[0].get_database(), Some("anastro"));
    }

    #[test]
    fn parses_socket_urls() {
        let t = Target::parse("postgres:///anastro?host=/run/postgresql&user=anastro").unwrap();
        assert!(!t.read_write);
        assert_eq!(t.hosts.len(), 1);
        assert_eq!(t.hosts[0].get_username(), "anastro");
    }

    #[test]
    fn rejects_unknown_session_attrs() {
        assert!(Target::parse("postgres://h/db?target_session_attrs=standby").is_err());
    }
}
