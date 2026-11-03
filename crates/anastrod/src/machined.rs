//! `machined`: owns the node's iroh identity and endpoint (§5.1). Serves the node
//! API (`anastro/node/1`) itself and hands `anastro/api/1` to `apid`, so node
//! operations keep working while Postgres or `apid` is down.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anastro_api::auth::{Identities, Snapshot, parse_snapshot};
use anastro_api::node::{Backups, ConfigStore, NodeState, Postgres, spawn_scheduler};
use anastro_iroh_transport::{self as iroh, EndpointSet, Enrolled, Handler};
use anyhow::Context;
use tokio::sync::watch;

const POLL: Duration = Duration::from_secs(1);

#[derive(clap::Args)]
pub struct Args {
    /// This node's name (`nodes/<name>.toml`).
    #[arg(long, env = "ANASTRO_NODE_NAME")]
    node_name: String,

    /// iroh endpoint address (UDP), for both ALPNs (§5.2, §11.1).
    #[arg(long, env = "ANASTRO_IROH_LISTEN", default_value = "0.0.0.0:7444")]
    iroh_listen: SocketAddr,

    /// The node's iroh secret key, created on first start. Its endpoint ID is
    /// written next to it with an `.id` extension, where `apid` registers it.
    #[arg(long, env = "ANASTRO_IROH_KEY")]
    iroh_key: PathBuf,

    /// This node's home relay (`node.iroh.relay_url`, §11.3). Pinned, so the
    /// node's address is static: endpoint ID + this URL.
    #[arg(long, env = "ANASTRO_HOME_RELAY")]
    home_relay: Option<iroh::RelayUrl>,

    /// Who each enrolled endpoint is, as `apid` last wrote it (§11.4). Peers not
    /// in it are refused after the handshake. Missing: nobody is enrolled.
    #[arg(long, env = "ANASTRO_IDENTITIES_FILE")]
    identities: Option<PathBuf>,

    /// Forward `anastro/api/1` streams to `apid` on this Unix socket.
    #[arg(long, env = "ANASTRO_API_SOCKET")]
    apid_socket: Option<PathBuf>,

    /// Services the node API can inspect and restart, as `name=unit`.
    #[arg(long = "service", env = "ANASTRO_SERVICES", value_delimiter = ',', value_parser = parse_service)]
    services: Vec<(String, String)>,

    /// Patroni's REST API on this node (HA mode, §6.1).
    #[arg(long, env = "ANASTRO_PATRONI_URL")]
    patroni_url: Option<String>,

    /// Basic auth for Patroni's unsafe REST endpoints (switchover, restart, config).
    #[arg(
        long,
        env = "ANASTRO_PATRONI_USERNAME",
        requires = "patroni_password_file"
    )]
    patroni_username: Option<String>,

    #[arg(long, env = "ANASTRO_PATRONI_PASSWORD_FILE")]
    patroni_password_file: Option<PathBuf>,

    /// The Postgres unit in single mode.
    #[arg(
        long,
        env = "ANASTRO_POSTGRES_UNIT",
        default_value = "postgresql.service"
    )]
    postgres_unit: String,

    /// The config repo the image was built with (`anastro.toml` + `nodes/`). The
    /// node runs this node's config from it until one is applied (§4.4).
    #[arg(long, env = "ANASTRO_CONFIG_SEED")]
    config_seed: Option<PathBuf>,

    /// Where the last applied config is kept.
    #[arg(long, env = "ANASTRO_CONFIG_STATE")]
    config_state: PathBuf,

    /// Runs `wal-g` with the environment in `--walg-env` (§7). Without it the
    /// node takes no backups.
    #[arg(long, env = "ANASTRO_WALG", requires_all = ["pgdata", "secrets_dir"])]
    walg: Option<PathBuf>,

    /// WAL-G's environment, rendered from the config.
    #[arg(
        long,
        env = "ANASTRO_WALG_ENV",
        default_value = "/run/anastro-backup/walg.env"
    )]
    walg_env: PathBuf,

    /// Secret references resolve to files here (`secret:a/b` is `<dir>/a/b`).
    #[arg(long, env = "ANASTRO_SECRETS_DIR")]
    secrets_dir: Option<PathBuf>,

    /// The OS user Postgres runs as.
    #[arg(long, env = "ANASTRO_PG_USER", default_value = "postgres")]
    pg_user: String,

    /// Postgres's Unix socket directory.
    #[arg(long, env = "ANASTRO_PG_SOCKET", default_value = "/run/postgresql")]
    pg_socket: String,

    /// Postgres's data directory.
    #[arg(long, env = "ANASTRO_PGDATA")]
    pgdata: Option<PathBuf>,

    /// Accept iroh connections from endpoints that aren't enrolled. They are still
    /// anonymous to both APIs. Local development only.
    #[arg(long)]
    iroh_allow_any: bool,
}

fn parse_service(s: &str) -> Result<(String, String), String> {
    let (name, unit) = s
        .split_once('=')
        .ok_or_else(|| format!("{s:?}: expected name=unit"))?;
    Ok((name.trim().to_owned(), unit.trim().to_owned()))
}

pub async fn run(args: Args) -> anyhow::Result<()> {
    let key = iroh::load_or_create_key(&args.iroh_key)?;
    let id = key.public();
    iroh::write_atomic(
        &args.iroh_key.with_extension("id"),
        format!("{id}\n").as_bytes(),
        0o644,
    )
    .context("writing endpoint id")?;

    let (identities, endpoints) = match &args.identities {
        Some(path) => follow(path.clone()),
        None => {
            let (_, ids) = watch::channel(Arc::new(Snapshot::new()));
            let (_, set) = watch::channel(EndpointSet::default());
            (ids, set)
        }
    };
    let enrolled = if args.iroh_allow_any {
        tracing::warn!("--iroh-allow-any: accepting every iroh peer");
        None
    } else {
        Some(Enrolled::from_receiver(endpoints))
    };

    let endpoint = iroh::bind(
        key,
        &iroh::Options {
            listen: Some(args.iroh_listen),
            relays: args.home_relay.iter().cloned().collect(),
            enrolled: enrolled.clone(),
        },
    )
    .await
    .context("binding iroh endpoint")?;

    let postgres = match args.patroni_url {
        Some(url) => {
            let mut headers = reqwest::header::HeaderMap::new();
            if let (Some(user), Some(file)) = (&args.patroni_username, &args.patroni_password_file)
            {
                let password = std::fs::read_to_string(file)
                    .with_context(|| format!("reading {}", file.display()))?;
                let token = data_encoding::BASE64
                    .encode(format!("{user}:{}", password.trim_end()).as_bytes());
                let mut value = reqwest::header::HeaderValue::from_str(&format!("Basic {token}"))?;
                value.set_sensitive(true);
                headers.insert(reqwest::header::AUTHORIZATION, value);
            }
            Postgres::Patroni {
                url: url.trim_end_matches('/').to_owned(),
                http: reqwest::Client::builder()
                    .timeout(Duration::from_secs(60))
                    .default_headers(headers)
                    .build()?,
            }
        }
        None => Postgres::Single {
            unit: args.postgres_unit,
        },
    };
    let seed = match &args.config_seed {
        Some(dir) => {
            let cfg = anastro_config::Repo::load(dir)
                .and_then(|r| r.node_config(&args.node_name))
                .with_context(|| format!("config seed {}", dir.display()))?;
            Some(toml::to_string(&cfg)?)
        }
        None => None,
    };
    let config = Arc::new(ConfigStore::open(args.config_state, seed)?);
    let backups = args.walg.map(|walg| {
        Arc::new(Backups::new(
            walg,
            args.walg_env,
            args.secrets_dir.expect("required with --walg"),
            args.pg_user,
            args.pg_socket,
            args.pgdata.expect("required with --walg"),
        ))
    });
    let state = NodeState {
        node: args.node_name,
        services: args.services,
        postgres,
        config,
        backups,
    };
    if state.backups.is_some() {
        spawn_scheduler(state.clone());
    }
    let node = anastro_api::node_app(state, Identities::Snapshot(identities));
    let mut handlers = vec![(iroh::NODE_ALPN, Handler::Router(node))];
    if let Some(socket) = args.apid_socket {
        handlers.push((iroh::API_ALPN, Handler::Forward(socket)));
    }
    let router = iroh::serve(endpoint, handlers, enrolled);
    tracing::info!(addr = %args.iroh_listen, endpoint_id = %id, home_relay = ?args.home_relay, "machined serving anastro/node/1");

    crate::shutdown_signal().await;
    router.shutdown().await.ok();
    Ok(())
}

/// Follow the identities file: who each peer is, and the set allowed in. A
/// missing file means nobody; an unreadable or malformed one keeps the last good
/// snapshot.
fn follow(path: PathBuf) -> (watch::Receiver<Arc<Snapshot>>, watch::Receiver<EndpointSet>) {
    let (ids_tx, ids_rx) = watch::channel(Arc::new(Snapshot::new()));
    let (set_tx, set_rx) = watch::channel(EndpointSet::default());
    let publish = move |snapshot: Snapshot| {
        let set: HashSet<_> = snapshot.keys().copied().collect();
        tracing::info!(count = set.len(), "enrolled endpoints");
        ids_tx.send_replace(Arc::new(snapshot));
        set_tx.send_replace(Arc::new(set));
    };
    let mut last: Option<String> = None;
    let mut load = move || {
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => {
                tracing::error!(path = %path.display(), error = %e, "identities unreadable; keeping the previous set");
                return;
            }
        };
        if last.as_deref() == Some(text.as_str()) {
            return;
        }
        let parsed = if text.is_empty() {
            Ok(HashMap::new())
        } else {
            parse_snapshot(&text)
        };
        match parsed {
            Ok(snapshot) => publish(snapshot),
            Err(e) => {
                tracing::error!(path = %path.display(), error = %e, "identities malformed; keeping the previous set")
            }
        }
        last = Some(text);
    };
    load();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(POLL).await;
            load();
        }
    });
    (ids_rx, set_rx)
}
