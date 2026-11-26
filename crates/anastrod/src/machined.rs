//! `machined`: owns the node's iroh identity and endpoint (§5.1), and runs the
//! node from its config (§3). Serves the node API (`anastro/node/1`) itself and
//! hands `anastro/api/1` to `apid`, so node operations keep working while
//! Postgres or `apid` is down.
//!
//! The image carries no config. Until it has one the node is in maintenance
//! mode (§3.4): it serves the maintenance API to anyone and prints a ticket for
//! reaching it, and takes the first config that arrives there, on an
//! `ANASTROCFG` disk, or at `--config-seed` (§4.4). `machined` then renders every
//! service's settings from it and starts the ones the node needs.

use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anastro_agent_proto::dwfs_key::KEY_ALPN;
use anastro_api::auth::{Identities, Snapshot, parse_snapshot};
use anastro_api::node::install::install;
use anastro_api::node::maintenance::Maintenance;
use anastro_api::node::services::{self, Layout};
use anastro_api::node::{
    Backups, ConfigStore, NodeState, Postgres, Reset, Secrets, spawn_alerts, spawn_converge,
    spawn_scheduler,
};
use anastro_api_types::SignedConfig;
use anastro_config::Config;
use anastro_iroh_transport::{
    self as iroh, EndpointAddr, EndpointSet, Enrolled, Handler, SecretKey, TransportAddr,
};
use anyhow::Context;
use tokio::process::Command;
use tokio::sync::{Notify, watch};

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

    /// Forward `dwfs-key/1` streams to `keyd` on this Unix socket, when the
    /// node runs it (§13.13).
    #[arg(long, env = "ANASTRO_KEYD_FORWARD_SOCKET")]
    keyd_socket: Option<PathBuf>,

    /// Forward `dwfs/1` streams to `apid` on this Unix socket (§13.10).
    #[arg(long, env = "ANASTRO_DWFS_SOCKET")]
    apid_dwfs_socket: Option<PathBuf>,

    /// Forward host agents' `anastro/agent/1` streams to `apid` on this Unix
    /// socket (§2.3).
    #[arg(long, env = "ANASTRO_AGENT_SOCKET")]
    apid_agent_socket: Option<PathBuf>,

    /// Dial enrolled host agents' `anastro/host/1` for `apid` from here (§5.2):
    /// `apid` has no endpoint of its own. Readable by the `anastro` group.
    #[arg(long, env = "ANASTRO_HOST_DIAL_SOCKET")]
    host_dial_socket: Option<PathBuf>,

    /// `apid`'s control socket, to pause its writes at a Postgres cutover (§6.2).
    #[arg(
        long,
        env = "ANASTRO_APID_CONTROL_SOCKET",
        default_value = "/run/anastro-apid/control.sock"
    )]
    apid_control_socket: PathBuf,

    /// Patroni requires the watchdog (§6.1): `false` only where nodes share a
    /// kernel, and so its one watchdog (the KVM dev cluster's containers).
    #[arg(long, env = "ANASTRO_PATRONI_WATCHDOG", default_value_t = true, action = clap::ArgAction::Set)]
    patroni_watchdog: bool,

    /// Where the node keeps the last config applied to it.
    #[arg(long, env = "ANASTRO_CONFIG_STATE")]
    config_state: PathBuf,

    /// A first config (`anastroctl cluster config sign`), when the node has none. Without
    /// it, `machined` looks for an `ANASTROCFG` disk holding `config.json`.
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

    /// Every Postgres major the image ships: `17=/nix/store/…/bin,18=…` (§6.5).
    #[arg(long, env = "ANASTRO_POSTGRES_MAJORS", value_parser = majors, default_value = "")]
    postgres_majors: std::collections::BTreeMap<u32, PathBuf>,

    /// The image's Postgres settings, for a major its stock unit wasn't built for.
    #[arg(
        long,
        env = "ANASTRO_POSTGRES_CONF",
        required_if_eq("manage_services", "true")
    )]
    postgres_conf: Option<PathBuf>,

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

    /// systemd-sysupdate, which writes upgrades to the inactive slot (§9.3).
    #[arg(
        long,
        env = "ANASTRO_SYSUPDATE",
        required_if_eq("manage_services", "true")
    )]
    sysupdate: Option<PathBuf>,

    /// Booted from the installer: the image to install (systemd-repart
    /// definitions) to the first config's `node.install_disk` (§3.4). The
    /// node then reboots into it rather than starting anything here.
    #[arg(long, env = "ANASTRO_INSTALL", conflicts_with = "node_name")]
    install: Option<PathBuf>,

    /// What `anastroctl node reset` erases besides `machined`'s own directory and
    /// the secrets: files, and directories whose contents go (§9.4).
    #[arg(long, env = "ANASTRO_RESET_ERASE", value_delimiter = ',')]
    reset_erase: Vec<PathBuf>,

    /// `apid`'s bootstrap-admin file: `PUT /v1/bootstrap-admin` writes the
    /// device the operator names to it (§18.3).
    #[arg(long, env = "ANASTRO_BOOTSTRAP_ADMIN_FILE")]
    bootstrap_admin_file: Option<PathBuf>,

    /// On a worker node: the host agent's endpoint ID (`iroh.id` here), which
    /// `machined` vouches for with the node's key (§2.3).
    #[arg(long, env = "ANASTRO_HOSTAGENT_STATE", default_value = anastro_hostagent::STATE_DIR)]
    hostagent_state: PathBuf,

    /// Where the host agent reads that proof.
    #[arg(long, env = "ANASTRO_HOSTAGENT_PROOF", default_value = anastro_hostagent::PROOF)]
    hostagent_proof: PathBuf,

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
    store.pin(id.to_string());
    if args.install.is_some() {
        // An install that didn't finish: start over.
        store.forget().context("dropping the config")?;
        maintenance(&args, &key, &store).await?;
        crate::shutdown_signal().await;
        return Ok(());
    }
    let config = match (store.config(), &args.node_name) {
        (Some(cfg), _) => Some(cfg),
        (None, Some(_)) => None,
        (None, None) => {
            let cfg = maintenance(&args, &key, &store).await?;
            std::fs::remove_file(Reset::marker(state_dir(&args))).ok();
            Some(cfg)
        }
    };

    let layout = args.manage_services.then(|| {
        let agents_token = data_encoding::HEXLOWER.encode(&SecretKey::generate().to_bytes());
        Layout {
            run_dir: args.run_dir.clone(),
            agents_token,
            secrets_dir: args.secrets_dir.clone(),
            postgres_bin: args.postgres_bin.clone().expect("required"),
            postgres_majors: args.postgres_majors.clone(),
            postgres_conf: args.postgres_conf.clone().expect("required"),
            postgres_state: args.config_state.with_file_name("postgres.json"),
            post_bootstrap: args.post_bootstrap.clone().expect("required"),
            walg: args.walg.clone().expect("required"),
            sysupdate: args.sysupdate.clone().expect("required"),
            downloads: args.config_state.with_file_name("release"),
            release_floor: args.config_state.with_file_name("release-floor.json"),
            restore_hold: args.config_state.with_file_name("restore-hold"),
            unit_dir: "/run/systemd/system".into(),
            network_dir: "/run/systemd/network".into(),
            apid_control: args.apid_control_socket.clone(),
            meminfo: "/proc/meminfo".into(),
            dwfsd: Path::new("/etc/systemd/system")
                .join(services::DWFSD)
                .exists(),
            egress: Path::new("/etc/systemd/system")
                .join(services::EGRESS)
                .exists(),
            patroni_watchdog: args.patroni_watchdog,
        }
    });
    // The network first: a sealed node must be reachable to be unsealed.
    if let (Some(cfg), Some(layout)) = (&config, &layout) {
        services::network_up(cfg, layout, true)
            .await
            .context("configuring the node's network")?;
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
        // The config's operator keys get in whatever the database says, and
        // so does the bundle's recovery key (§18.3), which only recovers an admin.
        let recovery =
            Enrolled::watch_file(args.run_dir.join(anastro_api::node::services::RECOVERY_KEY));
        Some(
            Enrolled::from_receiver(endpoints)
                .union(Enrolled::from_receiver(store.operators()))
                // And its deploy and plan keys (§4.4): the gate decides
                // what each may call.
                .union(Enrolled::from_receiver(store.deployers()))
                .union(Enrolled::from_receiver(store.planners()))
                .union(recovery),
        )
    };
    let objects = enrolled
        .as_ref()
        .map(|_| crate::relay::config_nodes(store.clone()));
    // §11.3: pinned, so the node's address is static: endpoint ID + this URL.
    let home_relay: Option<iroh::RelayUrl> = config
        .as_ref()
        .and_then(|c| c.node.as_ref()?.iroh.relay_url.as_deref().map(str::parse))
        .transpose()
        .context("node.iroh.relay_url")?;
    let net = Net {
        key: &key,
        enrolled: &enrolled,
        objects: &objects,
        home_relay: &home_relay,
        identities: &identities,
    };

    // §8: secrets the node holds come back on every boot; without all the
    // config needs it stays sealed, serving the node API, until it has them.
    let secrets = layout.as_ref().map(|l| {
        Secrets::new(
            l.secrets_dir.clone(),
            args.config_state.with_file_name("secrets"),
        )
    });
    if let (Some(cfg), Some(secrets)) = (&config, &secrets) {
        let restored = secrets
            .restore(anastro_api::node::secrets_at_rest(cfg))
            .await
            .context("unsealing the node's secrets")?;
        tracing::info!(count = restored, "unsealed the secrets this node holds");
        let missing = secrets.missing(cfg);
        if !missing.is_empty() {
            tracing::warn!(
                missing = missing.join(", "),
                "sealed: waiting for `anastroctl cluster unseal`"
            );
            let mut state = node_state(&args, Some(cfg), None, None, store.clone())?;
            state.secrets = Some(secrets.clone());
            let router = serve(&args, &net, state, false).await?;
            // Peers may unseal it too, if its config names them (§8.4).
            let asking = tokio::spawn({
                let endpoint = router.endpoint().clone();
                let (store, secrets) = (store.clone(), secrets.clone());
                let port = args.iroh_listen.port();
                async move {
                    anastro_api::node::unseal::ask_peers(endpoint, &store, &secrets, port).await
                }
            });
            secrets.unsealed.notified().await;
            asking.abort();
            // Let the reply reach whoever unsealed it before the endpoint closes.
            tokio::time::sleep(Duration::from_secs(1)).await;
            router.shutdown().await.ok();
            tracing::info!("unsealed");
        }
    }

    // A config applied while it was sealed.
    let config = store.config().or(config);
    let plan = match (&config, &layout) {
        (Some(cfg), Some(layout)) => Some(services::plan(cfg, layout)?),
        _ => None,
    };
    if let (Some(plan), Some(layout)) = (&plan, &layout) {
        services::reconcile(plan, layout)
            .await
            .context("starting the node's services")?;
    }

    if args.manage_services {
        crate::hostagent::Proof {
            key: key.clone(),
            store: store.clone(),
            listen: args.iroh_listen,
            id_file: args.hostagent_state.join("iroh.id"),
            proof_file: args.hostagent_proof.clone(),
        }
        .spawn();
        crate::relay::spawn_nodes_file(store.clone(), args.run_dir.join(services::RELAY_NODES));
        // The gateway admits this node, whose forwarder it serves locally,
        // whether or not its config is pinned to endpoints yet (§12.5).
        // Pass the private identity so relay.rs derives the endpoint instead
        // of accepting an ID from configuration or a command-line argument.
        crate::relay::spawn_objects_nodes_file(
            store.clone(),
            args.run_dir.join(services::OBJECTS_NODES),
            &key,
        );
        crate::relay::spawn_storage_nodes_file(
            store.clone(),
            args.run_dir.join(services::STORAGE_NODES),
            args.iroh_listen.port(),
        );
    }
    let objects_store = store.clone();

    let readiness_file = layout.as_ref().map(|l| l.run_dir.join("readiness.json"));
    let mut state = node_state(&args, config.as_ref(), plan.as_ref(), layout, store)?;
    state.secrets = secrets;
    if args.manage_services {
        let hardware = hardware(&args, &state).await;
        hardware.clone().spawn();
        state.hardware = Some(hardware);
    }
    if state.backups.is_some() {
        spawn_scheduler(state.clone());
    }
    spawn_converge(state.clone());
    if state.layout.is_some() {
        spawn_alerts(state.clone());
        tokio::spawn({
            let state = state.clone();
            async move { anastro_api::node::resume_pg_upgrade(&state).await }
        });
    }
    let router = serve(&args, &net, state, true).await?;
    if args.manage_services {
        crate::objects::Forwarder {
            streams: iroh::Streams::new(router.endpoint().clone(), iroh::OBJECTS_ALPN),
            store: objects_store,
            iroh_port: args.iroh_listen.port(),
            local: services::OBJECTS_SOCKET.into(),
        }
        .spawn();
    }

    crate::shutdown_signal().await;
    if let Some(path) = readiness_file {
        std::fs::remove_file(path).ok();
    }
    router.shutdown().await.ok();
    Ok(())
}

/// The socket `apid` asks to dial host agents through: root's, for the
/// `anastro` group (`apid` and `schedd`) where there is one.
fn dial_socket(path: &Path, group: &str) -> anyhow::Result<tokio::net::UnixListener> {
    use std::os::unix::fs::PermissionsExt;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(e).with_context(|| format!("removing {}", path.display()));
        }
        _ => {}
    }
    let listener = tokio::net::UnixListener::bind(path)
        .with_context(|| format!("binding {}", path.display()))?;
    let mode = match services::gid(group) {
        Ok(gid) => {
            std::os::unix::fs::chown(path, None, Some(gid))?;
            0o660
        }
        Err(_) => 0o600,
    };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    Ok(listener)
}

/// What every phase serves the node API with.
struct Net<'a> {
    key: &'a SecretKey,
    enrolled: &'a Option<Enrolled>,
    /// The signed config's nodes, admitted to this node's gateway.
    objects: &'a Option<Enrolled>,
    home_relay: &'a Option<iroh::RelayUrl>,
    identities: &'a watch::Receiver<Arc<Snapshot>>,
}

/// Bind the node's endpoint and serve the node API with `state`, and hand
/// `anastro/api/1` to `apid` once it runs.
async fn serve(
    args: &Args,
    net: &Net<'_>,
    state: NodeState,
    with_apid: bool,
) -> anyhow::Result<iroh::ProtocolRouter> {
    let endpoint = iroh::bind(
        net.key.clone(),
        &iroh::Options {
            listen: Some(args.iroh_listen),
            relays: net.home_relay.iter().cloned().collect(),
            enrolled: net.enrolled.clone(),
            objects: net.objects.clone(),
        },
    )
    .await
    .context("binding iroh endpoint")?;
    let node = state.node.clone();
    let keyd = state
        .services
        .iter()
        .any(|(_, unit)| unit == services::KEYD);
    let unseal = anastro_api::node::unseal::app(state.clone());
    if let Some(path) = args.host_dial_socket.as_ref().filter(|_| with_apid) {
        let path = path.with_file_name("operations.sock");
        let listener = dial_socket(&path, "anastro")?;
        let ops = anastro_api::node::operations::app(state.clone());
        tokio::spawn(async move {
            if let Err(e) = axum::serve(listener, ops).await {
                tracing::error!(error = %e, "serving local operations");
            }
        });
    }
    let config_store = state.config.clone();
    let app = anastro_api::node_app(state, Identities::Snapshot(net.identities.clone()));
    let mut handlers = vec![(iroh::NODE_ALPN, Handler::Router(app))];
    if let Some(socket) = args.apid_socket.clone().filter(|_| with_apid) {
        handlers.push((iroh::API_ALPN, Handler::Forward(socket)));
    }
    if let Some(socket) = args.keyd_socket.clone().filter(|_| with_apid && keyd) {
        handlers.push((KEY_ALPN, Handler::Forward(socket)));
    }
    if let Some(socket) = args.apid_dwfs_socket.clone().filter(|_| with_apid) {
        handlers.push((iroh::DWFS_ALPN, Handler::Forward(socket)));
    }
    if let Some(socket) = args.apid_agent_socket.clone().filter(|_| with_apid) {
        handlers.push((iroh::AGENT_ALPN, Handler::Forward(socket)));
    }
    // A storage node's gateway, once it runs (§12.5); elsewhere the socket
    // isn't there and the stream ends.
    if with_apid && args.manage_services {
        handlers.push((
            iroh::OBJECTS_ALPN,
            Handler::Forward(services::OBJECTS_SOCKET.into()),
        ));
        handlers.push((
            iroh::GARAGE_ADMIN_ALPN,
            Handler::ForwardAllowed(
                services::GARAGE_ADMIN_SOCKET.into(),
                storage_allowed(config_store.clone()),
            ),
        ));
    }
    // Unsealed, it can unseal its peers (§8.4).
    if with_apid {
        // Open to endpoints that aren't enrolled, so bounded like apid's
        // agent socket.
        let admission = iroh::HttpAdmission::new(
            Arc::new(tokio::sync::Semaphore::new(64)),
            Duration::from_secs(10),
            Duration::from_secs(30),
            |_| true,
        );
        handlers.push((iroh::UNSEAL_ALPN, Handler::Admitted(unseal, admission)));
    }
    let router = iroh::serve_with_objects(
        endpoint,
        handlers,
        net.enrolled.clone(),
        net.objects.clone(),
    );
    if let Some(socket) = args.host_dial_socket.as_deref().filter(|_| with_apid) {
        let listener = dial_socket(socket, "anastro")?;
        let identities = net.identities.clone();
        let hosts: iroh::Allowed = Arc::new(move |id| {
            matches!(
                identities.borrow().get(id),
                Some(anastro_db::auth::Identity::Host { .. })
            )
        });
        tokio::spawn(iroh::serve_dial(
            listener,
            router.endpoint().clone(),
            iroh::HOST_ALPN,
            hosts,
        ));
        tracing::info!(socket = %socket.display(), "dialing host agents for apid");
    }
    if with_apid && args.manage_services {
        let socket = Path::new(services::GARAGE_ADMIN_DIAL_SOCKET);
        let listener = dial_socket(socket, "anastro-objects")?;
        let storage = storage_allowed(config_store);
        tokio::spawn(iroh::serve_dial(
            listener,
            router.endpoint().clone(),
            iroh::GARAGE_ADMIN_ALPN,
            storage,
        ));
        tracing::info!(socket = %socket.display(), "dialing storage peers for garage reconciliation");
    }
    tracing::info!(node, addr = %args.iroh_listen, endpoint_id = %net.key.public(), home_relay = ?net.home_relay, "machined serving anastro/node/1");
    Ok(router)
}

fn storage_allowed(store: Arc<ConfigStore>) -> iroh::Allowed {
    Arc::new(move |id| {
        store.signed_config().is_some_and(|(signed, cfg)| {
            signed.endpoints.iter().any(|(name, endpoint)| {
                cfg.storage_nodes.contains_key(name)
                    && endpoint
                        .parse::<iroh::EndpointId>()
                        .is_ok_and(|endpoint| &endpoint == id)
            })
        })
    })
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
            secrets: None,
            reset: reset(args),
            bootstrap_admin: None,
            alerts: Default::default(),
            hardware: None,
        });
    };
    let postgres = match plan.patroni_url() {
        Some(url) => {
            let password = std::fs::read_to_string(args.secrets_dir.join("postgres/restapi"))
                .context("reading postgres/restapi")?;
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
        // A worker-only node has no Postgres to back up (§2.3).
        backups: config.is_some_and(controlplane).then(|| {
            Arc::new(Backups::new(
                layout.walg.clone(),
                "/run/anastro-backup/walg.env".into(),
                layout.secrets_dir.clone(),
                plan.pg_user().into(),
                plan.pg_socket().into(),
                plan.pgdata.clone(),
                plan.pg_bin.clone(),
                plan.walg_prefix.clone(),
            ))
        }),
        layout: Some(Arc::new(layout)),
        secrets: None,
        reset: reset(args),
        bootstrap_admin: args.bootstrap_admin_file.clone(),
        alerts: Default::default(),
        hardware: None,
    })
}

/// The node's hardware collector (§2.4): its roles' directories follow the
/// config, and a node without a host agent benchmarks itself once it's
/// ready (a worker's host agent asks before it takes machines).
async fn hardware(args: &Args, state: &NodeState) -> Arc<anastro_hardware::Collector> {
    use anastro_config::Role;
    use anastro_hardware::RoleDir;
    let system = state_dir(args).to_owned();
    let roles = {
        let store = state.config.clone();
        let system = system.clone();
        move || {
            let roles = store
                .config()
                .and_then(|c| c.node.map(|n| n.roles))
                .unwrap_or_default();
            let mut dirs = vec![RoleDir::new("system", &system)];
            if roles.contains(&Role::Controlplane)
                && let Some(pg) = ["/var/lib/patroni", "/var/lib/postgresql"]
                    .into_iter()
                    .find(|p| Path::new(p).is_dir())
            {
                dirs.push(RoleDir::new("postgres", pg));
            }
            if roles.contains(&Role::Worker) {
                dirs.push(RoleDir::new("vm_disk", VM_DIR));
            }
            if roles.contains(&Role::Storage) {
                dirs.push(RoleDir::new("objects", GARAGE_DIR));
            }
            dirs.retain(|d| d.path.is_dir());
            dirs
        }
    };
    let enroll = {
        let store = state.config.clone();
        let healthy = args.run_dir.join("healthy");
        move || {
            store
                .config()
                .and_then(|c| c.node)
                .is_some_and(|n| !n.roles.contains(&Role::Worker))
                && healthy.exists()
        }
    };
    anastro_hardware::Collector::new(anastro_hardware::Options {
        node: state.node.clone(),
        roles: Box::new(roles),
        enroll: Box::new(enroll),
        report_path: args.run_dir.join("hardware.json"),
        cache_path: system.join("hardware-benchmark.json"),
        request_paths: vec![
            args.run_dir.join("hardware-request.json"),
            anastro_hardware::APID_REQUEST.into(),
            anastro_hardware::OBJECTS_REQUEST.into(),
        ],
    })
    .await
}

/// `node.worker.vm_disk`'s mount point, and Garage's directory (§2.3, §12.5).
const VM_DIR: &str = "/var/lib/anastro-vms";
const GARAGE_DIR: &str = "/var/lib/anastro-garage";

fn controlplane(cfg: &Config) -> bool {
    cfg.node
        .as_ref()
        .is_some_and(|n| n.roles.contains(&anastro_config::Role::Controlplane))
}

/// `machined`'s directory on `/var`, where it keeps the config.
fn state_dir(args: &Args) -> &Path {
    args.config_state.parent().unwrap_or(Path::new("/"))
}

/// What a reset erases (§9.4), when `machined` manages the node.
fn reset(args: &Args) -> Option<Arc<Reset>> {
    args.manage_services.then(|| {
        Arc::new(Reset {
            key: args.iroh_key.clone(),
            state_dir: state_dir(args).to_owned(),
            erase: std::iter::once(args.secrets_dir.clone())
                .chain(args.reset_erase.iter().cloned())
                .collect(),
        })
    })
}

/// Maintenance mode (§3.4): serve the maintenance API to anyone and say how to
/// reach it, until a first config arrives over it or from a seed. On the
/// installer, the node installs itself with it and reboots.
async fn maintenance(
    args: &Args,
    key: &SecretKey,
    store: &Arc<ConfigStore>,
) -> anyhow::Result<Config> {
    let endpoint = iroh::bind(
        key.clone(),
        &iroh::Options {
            listen: Some(args.iroh_listen),
            relays: Vec::new(),
            enrolled: None,
            objects: None,
        },
    )
    .await
    .context("binding iroh endpoint")?;
    let adopted = Arc::new(Notify::new());
    let app = anastro_api::maintenance_app(Maintenance {
        endpoint_id: key.public().to_string(),
        store: store.clone(),
        adopted: adopted.clone(),
        install: args.install.clone(),
    });
    let router = iroh::serve(
        endpoint.clone(),
        vec![(iroh::NODE_ALPN, Handler::Router(app))],
        None,
    );
    announce(&endpoint).await;
    let seeds = !Reset::marker(state_dir(args)).exists();
    if !seeds {
        tracing::warn!(
            "reset: taking a config over the maintenance API only, not from an ANASTROCFG disk"
        );
    }
    let config = loop {
        let seed = async {
            if seeds {
                first_config(store, args.config_seed.as_deref()).await
            } else {
                std::future::pending().await
            }
        };
        // Over the API, the handler has installed it already.
        let cfg = tokio::select! {
            () = adopted.notified() => break store.config().expect("adopted"),
            cfg = seed => cfg,
        };
        let Some(payload) = &args.install else {
            break cfg;
        };
        match install(&cfg, payload).await {
            Ok(disk) => {
                tracing::warn!(disk = %disk.display(), "installed; rebooting into it");
                Command::new("systemctl").arg("reboot").status().await?;
                break cfg;
            }
            Err(e) => {
                tracing::error!(error = format!("{e:#}"), "installing");
                store.forget().context("dropping the config")?;
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
        }
    };
    // Let the reply reach whoever applied it before the endpoint closes.
    tokio::time::sleep(Duration::from_secs(1)).await;
    router.shutdown().await.ok();
    Ok(config)
}

/// Log the ticket, and show it with a QR code on the console, where whoever
/// racked the machine can read it.
async fn announce(endpoint: &iroh::Endpoint) {
    let mut addr = endpoint.addr();
    for _ in 0..50 {
        if addr.ip_addrs().any(|a| reachable(a.ip())) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        addr = endpoint.addr();
    }
    let mut addrs: Vec<SocketAddr> = addr
        .ip_addrs()
        .filter(|a| reachable(a.ip()))
        .copied()
        .collect();
    if addrs.is_empty() {
        addrs = addr.ip_addrs().copied().collect();
    }
    let ticket = iroh::ticket(
        &EndpointAddr::new(addr.id).with_addrs(addrs.into_iter().map(TransportAddr::Ip)),
    );
    tracing::warn!(
        ticket,
        "maintenance mode: no config yet; apply one with `anastroctl cluster apply -n <node> --maintenance <ticket>`, or attach an ANASTROCFG disk"
    );
    let qr = qrcode::QrCode::new(&ticket)
        .map(|qr| {
            qr.render::<qrcode::render::unicode::Dense1x2>()
                .quiet_zone(true)
                .build()
        })
        .unwrap_or_default();
    let banner = format!(
        "\n{qr}\nAnastro maintenance mode: this node has no config. From a machine with the\nconfig repo and an operator key:\n\n  anastroctl cluster apply -n <node> --maintenance {ticket}\n\n"
    );
    if let Err(e) = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/console")
        .and_then(|mut console| console.write_all(banner.as_bytes()))
    {
        tracing::debug!(error = %e, "writing the ticket to the console");
    }
    // The getty that starts after us clears the console, so the banner is
    // also its issue (the image's /etc/issue links here), and the gettys
    // already running reprint it. The login prompt under it is no use: the
    // image has no password to log in with.
    // Without a config, nothing has made the run directory yet.
    let issue = std::fs::create_dir_all(Path::new(ISSUE).parent().expect("a directory"))
        .and_then(|()| std::fs::write(ISSUE, &banner))
        .and_then(|()| std::fs::write("/run/agetty.reload", ""));
    if let Err(e) = issue {
        tracing::debug!(error = %e, "writing the ticket to the gettys' issue");
    }
}

/// The image's `/etc/issue` (nix/modules/image.nix).
const ISSUE: &str = "/run/anastro/issue";

fn reachable(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => !v4.is_loopback() && !v4.is_link_local() && !v4.is_unspecified(),
        IpAddr::V6(v6) => !v6.is_loopback() && !v6.is_unspecified() && !v6.is_unicast_link_local(),
    }
}

/// Wait for a first config from a seed: `--config-seed`, or `config.json` on a
/// disk labeled `ANASTROCFG`. It must be signed by an operator key it lists.
async fn first_config(store: &ConfigStore, seed: Option<&Path>) -> Config {
    let mut said = None;
    loop {
        let found = match seed {
            Some(path) => read_seed(path),
            None => read_seed_disk().await,
        };
        let result = found.and_then(|signed| match signed {
            Some(signed) => {
                let cfg = store.adopt(signed).map_err(|e| anyhow::anyhow!("{e}"))?;
                if let Err(why) = anastro_api::node::maintenance::preflight(&cfg) {
                    store.forget().context("dropping the config")?;
                    anyhow::bail!(why);
                }
                Ok(Some(cfg))
            }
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
            Ok(None) => {}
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

fn majors(s: &str) -> Result<std::collections::BTreeMap<u32, PathBuf>, String> {
    s.split(',')
        .filter(|e| !e.is_empty())
        .map(|e| {
            let (m, bin) = e.split_once('=').ok_or("<major>=<bin dir>,…")?;
            Ok((m.parse().map_err(|e| format!("{m}: {e}"))?, bin.into()))
        })
        .collect()
}
