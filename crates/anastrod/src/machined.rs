//! `machined`: owns the node's iroh identity and endpoint (§5.1), and runs the
//! node from its config (§3). Serves the node API (`anastro/node/1`) itself and
//! hands `anastro/api/1` to `apid`, so node operations keep working while
//! Postgres or `apid` is down.
//!
//! The image carries no config. The node's first comes from an `ANASTROCFG`
//! disk (§4.4), or `--config-seed`; `machined` renders every service's settings
//! from it and starts the ones the node needs.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anastro_api::auth::{Identities, Snapshot, parse_snapshot};
use anastro_api::node::services::{self, Layout};
use anastro_api::node::{Backups, ConfigStore, NodeState, Postgres, spawn_scheduler};
use anastro_api_types::SignedConfig;
use anastro_config::Config;
use anastro_iroh_transport::{self as iroh, EndpointSet, Enrolled, Handler};
use anyhow::Context;
use tokio::process::Command;
use tokio::sync::watch;

const POLL: Duration = Duration::from_secs(1);
const SEED_LABEL: &str = "/dev/disk/by-label/ANASTROCFG";

#[derive(clap::Args)]
pub struct Args {
    /// iroh endpoint address (UDP), for both ALPNs (§5.2, §11.1).
    #[arg(long, env = "ANASTRO_IROH_LISTEN", default_value = "0.0.0.0:7444")]
    iroh_listen: SocketAddr,

    /// The node's iroh secret key, created on first start. Its endpoint ID is
    /// written next to it with an `.id` extension, where `apid` registers it.
    #[arg(long, env = "ANASTRO_IROH_KEY")]
    iroh_key: PathBuf,

    /// Who each enrolled endpoint is, as `apid` last wrote it (§11.4). Peers not
    /// in it are refused after the handshake. Missing: nobody is enrolled.
    #[arg(long, env = "ANASTRO_IDENTITIES_FILE")]
    identities: Option<PathBuf>,

    /// Forward `anastro/api/1` streams to `apid` on this Unix socket.
    #[arg(long, env = "ANASTRO_API_SOCKET")]
    apid_socket: Option<PathBuf>,

    /// Where the node keeps the last config applied to it.
    #[arg(long, env = "ANASTRO_CONFIG_STATE")]
    config_state: PathBuf,

    /// A first config (`anastroctl config sign`), when the node has none. Without
    /// it, `machined` waits for an `ANASTROCFG` disk holding `config.json`.
    #[arg(long, env = "ANASTRO_CONFIG_SEED")]
    config_seed: Option<PathBuf>,

    /// Run without a config, under this name: the node API only, nothing
    /// managed. Local development.
    #[arg(long, conflicts_with = "manage_services")]
    node_name: Option<String>,

    /// Render the services' settings from the config and start them (§3).
    #[arg(long, env = "ANASTRO_MANAGE_SERVICES")]
    manage_services: bool,

    /// Rendered settings.
    #[arg(long, env = "ANASTRO_RUN_DIR", default_value = "/run/anastro")]
    run_dir: PathBuf,

    /// Secrets as files; `secret:a/b` in the config is `<dir>/a/b`. A stand-in
    /// until secretd (§8).
    #[arg(
        long,
        env = "ANASTRO_SECRETS_DIR",
        default_value = "/run/anastro-secrets"
    )]
    secrets_dir: PathBuf,

    /// Postgres's binaries, for Patroni.
    #[arg(
        long,
        env = "ANASTRO_POSTGRES_BIN",
        required_if_eq("manage_services", "true")
    )]
    postgres_bin: Option<PathBuf>,

    /// Run by Patroni once it has bootstrapped: creates `apid`'s role.
    #[arg(
        long,
        env = "ANASTRO_POST_BOOTSTRAP",
        required_if_eq("manage_services", "true")
    )]
    post_bootstrap: Option<PathBuf>,

    /// Runs `wal-g` with the environment machined renders (§7).
    #[arg(long, env = "ANASTRO_WALG", required_if_eq("manage_services", "true"))]
    walg: Option<PathBuf>,

    /// Accept iroh connections from endpoints that aren't enrolled. They are still
    /// anonymous to both APIs. Local development only.
    #[arg(long)]
    iroh_allow_any: bool,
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

    let store = Arc::new(ConfigStore::open(args.config_state.clone())?);
    let config = match (store.config(), &args.node_name) {
        (Some(cfg), _) => Some(cfg),
        (None, Some(_)) => None,
        (None, None) => Some(first_config(&store, args.config_seed.as_deref()).await),
    };

    let layout = args.manage_services.then(|| Layout {
        run_dir: args.run_dir.clone(),
        secrets_dir: args.secrets_dir.clone(),
        postgres_bin: args.postgres_bin.clone().expect("required"),
        post_bootstrap: args.post_bootstrap.clone().expect("required"),
        walg: args.walg.clone().expect("required"),
        unit_dir: "/run/systemd/system".into(),
    });
    let plan = match (&config, &layout) {
        (Some(cfg), Some(layout)) => Some(services::plan(cfg, layout)?),
        _ => None,
    };
    if let (Some(plan), Some(layout)) = (&plan, &layout) {
        services::reconcile(plan, layout)
            .await
            .context("starting the node's services")?;
    }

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

    // §11.3: pinned, so the node's address is static: endpoint ID + this URL.
    let home_relay: Option<iroh::RelayUrl> = config
        .as_ref()
        .and_then(|c| c.node.as_ref()?.iroh.relay_url.as_deref().map(str::parse))
        .transpose()
        .context("node.iroh.relay_url")?;
    let endpoint = iroh::bind(
        key,
        &iroh::Options {
            listen: Some(args.iroh_listen),
            relays: home_relay.iter().cloned().collect(),
            enrolled: enrolled.clone(),
        },
    )
    .await
    .context("binding iroh endpoint")?;

    let state = node_state(&args, config.as_ref(), plan.as_ref(), layout, store)?;
    if state.backups.is_some() {
        spawn_scheduler(state.clone());
    }
    let node = state.node.clone();
    let app = anastro_api::node_app(state, Identities::Snapshot(identities));
    let mut handlers = vec![(iroh::NODE_ALPN, Handler::Router(app))];
    if let Some(socket) = args.apid_socket {
        handlers.push((iroh::API_ALPN, Handler::Forward(socket)));
    }
    let router = iroh::serve(endpoint, handlers, enrolled);
    tracing::info!(node, addr = %args.iroh_listen, endpoint_id = %id, home_relay = ?home_relay, "machined serving anastro/node/1");

    crate::shutdown_signal().await;
    router.shutdown().await.ok();
    Ok(())
}

fn node_state(
    args: &Args,
    config: Option<&Config>,
    plan: Option<&services::Plan>,
    layout: Option<Layout>,
    store: Arc<ConfigStore>,
) -> anyhow::Result<NodeState> {
    let node = config
        .and_then(|c| c.node.as_ref().map(|n| n.name.clone()))
        .or_else(|| args.node_name.clone())
        .context("no node name")?;
    let Some(plan) = plan else {
        return Ok(NodeState {
            node,
            services: Vec::new(),
            postgres: Postgres::Single {
                unit: services::POSTGRESQL.into(),
            },
            config: store,
            backups: None,
            layout: None,
        });
    };
    let postgres = match plan.patroni_url() {
        Some(url) => {
            let password = std::fs::read_to_string(args.secrets_dir.join("pg-restapi"))
                .context("reading pg-restapi")?;
            let token =
                data_encoding::BASE64.encode(format!("anastro:{}", password.trim_end()).as_bytes());
            let mut value = reqwest::header::HeaderValue::from_str(&format!("Basic {token}"))?;
            value.set_sensitive(true);
            let mut headers = reqwest::header::HeaderMap::new();
            headers.insert(reqwest::header::AUTHORIZATION, value);
            Postgres::Patroni {
                url,
                http: reqwest::Client::builder()
                    .timeout(Duration::from_secs(60))
                    .default_headers(headers)
                    .build()?,
            }
        }
        None => Postgres::Single {
            unit: services::POSTGRESQL.into(),
        },
    };
    let layout = layout.expect("a plan comes with a layout");
    Ok(NodeState {
        node,
        services: plan.services.clone(),
        postgres,
        config: store,
        backups: Some(Arc::new(Backups::new(
            layout.walg.clone(),
            "/run/anastro-backup/walg.env".into(),
            layout.secrets_dir.clone(),
            plan.pg_user().into(),
            plan.pg_socket().into(),
            plan.pgdata().into(),
        ))),
        layout: Some(Arc::new(layout)),
    })
}

/// Wait for a first config: `--config-seed`, or `config.json` on a disk labeled
/// `ANASTROCFG`. It must be signed by an operator key it lists.
async fn first_config(store: &ConfigStore, seed: Option<&Path>) -> Config {
    let mut said = None;
    loop {
        let found = match seed {
            Some(path) => read_seed(path),
            None => read_seed_disk().await,
        };
        let result = found.and_then(|signed| match signed {
            Some(signed) => store.adopt(signed).map(Some),
            None => Ok(None),
        });
        match result {
            Ok(Some(cfg)) => {
                tracing::info!(
                    node = cfg.node.as_ref().map(|n| n.name.as_str()),
                    "adopted a first config"
                );
                return cfg;
            }
            Ok(None) => {
                if said.is_none() {
                    tracing::warn!(
                        "no config yet: waiting for an ANASTROCFG disk with config.json"
                    );
                    said = Some(String::new());
                }
            }
            Err(e) => {
                let e = format!("{e:#}");
                if said.as_ref() != Some(&e) {
                    tracing::error!(error = e, "first config refused");
                }
                said = Some(e);
            }
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

fn read_seed(path: &Path) -> anyhow::Result<Option<SignedConfig>> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(Some(
        serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?,
    ))
}

async fn read_seed_disk() -> anyhow::Result<Option<SignedConfig>> {
    if !Path::new(SEED_LABEL).exists() {
        return Ok(None);
    }
    let dir = std::env::temp_dir().join("anastrocfg");
    std::fs::create_dir_all(&dir)?;
    let mounted = Command::new("mount")
        .args(["-o", "ro", SEED_LABEL])
        .arg(&dir)
        .status()
        .await?;
    anyhow::ensure!(mounted.success(), "mounting {SEED_LABEL}");
    let seed = read_seed(&dir.join("config.json"));
    Command::new("umount").arg(&dir).status().await.ok();
    seed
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
