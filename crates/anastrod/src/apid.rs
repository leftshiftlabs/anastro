use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anastro_api::dwfs::DwfsState;
use anastro_api::{AppState, ServeOptions};
use anastro_iroh_transport as iroh;
use anyhow::Context;
use dwfs_control::catalog::LeaseTiming;
use dwfs_control::config::DwfsConfig;
use dwfs_control::store::{LocalStore, ObjectStore};
use dwfs_control::token::LeaseSigner;

#[derive(clap::Args)]
pub struct Args {
    /// The immutable `[cluster].id`, returned with authenticated web identity.
    #[arg(long, env = "ANASTRO_CLUSTER_ID")]
    cluster_id: Option<String>,

    /// HTTP listen address (loopback; cloudflared and `anastroctl ui` reach it locally).
    #[arg(long, env = "ANASTRO_LISTEN", default_value = "127.0.0.1:7443")]
    listen: SocketAddr,

    /// Postgres URL. Without it apid runs with no database (health reports `disabled`).
    #[arg(long, env = "ANASTRO_DATABASE_URL")]
    database_url: Option<String>,

    /// File holding the database password (a systemd credential in production, §8.6).
    #[arg(long, env = "ANASTRO_DATABASE_PASSWORD_FILE")]
    database_password_file: Option<PathBuf>,

    /// Unix socket for the `anastro/api/1` streams `machined` forwards from the
    /// node's iroh endpoint (§5.2). Only `machined` may be able to reach it: the
    /// first line of each stream says which peer it came from.
    #[arg(long, env = "ANASTRO_API_SOCKET")]
    socket: Option<PathBuf>,

    /// Unix socket for the `dwfs/1` streams `machined` forwards (§13.10), on
    /// the same terms as `--socket`.
    #[arg(long, env = "ANASTRO_DWFS_SOCKET")]
    dwfs_socket: Option<PathBuf>,

    /// The lease-signing key (secret `dwfs/lease_signing_key`, §13.10). Without
    /// it `dwfs/1` grants no leases.
    #[arg(long, env = "ANASTRO_DWFS_LEASE_KEY_FILE")]
    dwfs_lease_key_file: Option<PathBuf>,

    /// `[filesystem.leases]` (§4.2).
    #[arg(long, env = "ANASTRO_DWFS_LEASE_TTL", default_value = "60s", value_parser = duration)]
    dwfs_lease_ttl: Duration,
    #[arg(long, env = "ANASTRO_DWFS_LEASE_RENEW_EVERY", default_value = "15s", value_parser = duration)]
    dwfs_lease_renew_every: Duration,
    #[arg(long, env = "ANASTRO_DWFS_LEASE_PAUSE_AFTER", default_value = "30s", value_parser = duration)]
    dwfs_lease_pause_after: Duration,

    /// The workspaces store and `[filesystem]` as `machined` renders them
    /// (`dwfs_control::config::DwfsConfig`): leases carry credentials minted
    /// from it, `PresignPuts` presigns into it, and uploads are checked in it.
    #[arg(long, env = "ANASTRO_DWFS_CONFIG", requires = "dwfs_secrets")]
    dwfs_config: Option<PathBuf>,

    /// Where the store's root credentials are, at their secret paths.
    #[arg(long, env = "ANASTRO_DWFS_SECRETS")]
    dwfs_secrets: Option<PathBuf>,

    /// Without `--dwfs-config`: a `local` workspaces store's directory, read
    /// to check uploads and adopt orphans (development).
    #[arg(long, env = "ANASTRO_DWFS_LOCAL_STORE")]
    dwfs_local_store: Option<PathBuf>,

    /// Unix socket for the `anastro/agent/1` streams of host agents, which
    /// `machined` forwards the same way (§2.3).
    #[arg(long, env = "ANASTRO_AGENT_SOCKET")]
    agent_socket: Option<PathBuf>,

    /// `machined`'s socket for dialing host agents' `anastro/host/1` with the
    /// node's identity (§5.2): how commands reach machines.
    #[arg(long, env = "ANASTRO_HOST_DIAL_SOCKET")]
    host_dial_socket: Option<PathBuf>,

    /// `machined`'s signed config, whose endpoints vouch for the host agents
    /// of worker nodes (§4.4).
    #[arg(long, env = "ANASTRO_NODE_CONFIG")]
    node_config: Option<PathBuf>,

    /// Atomic role-aware readiness report written by machined.
    #[arg(long, env = "ANASTRO_READINESS_FILE")]
    readiness_file: Option<PathBuf>,

    /// Unix socket `machined` pauses and repoints the database pool through
    /// (§6.2). Only root may use it.
    #[arg(long, env = "ANASTRO_CONTROL_SOCKET")]
    control_socket: Option<PathBuf>,

    /// This node's name; its endpoint ID is registered under it (§11.4).
    #[arg(long, env = "ANASTRO_NODE_NAME", requires = "node_id_file")]
    node_name: Option<String>,

    /// The node's endpoint ID, written by `machined` next to its key.
    #[arg(long, env = "ANASTRO_NODE_ID_FILE")]
    node_id_file: Option<PathBuf>,

    /// `machined`'s hardware report for this node, published to the
    /// database (§2.4).
    #[arg(long, env = "ANASTRO_HARDWARE_REPORT", default_value = anastro_hardware::REPORT)]
    hardware_report: PathBuf,

    /// Where a benchmark asked of this node is passed to `machined`.
    #[arg(long, env = "ANASTRO_HARDWARE_REQUEST", default_value = anastro_hardware::APID_REQUEST)]
    hardware_request: PathBuf,

    /// Write every enrolled endpoint and who it is here, for `machined` (§11.4).
    #[arg(long, env = "ANASTRO_IDENTITIES_FILE")]
    identities_file: Option<PathBuf>,

    /// Write the enrolled endpoints here for the local relay (§11.4).
    #[arg(long, env = "ANASTRO_RELAY_ENROLLED")]
    relay_enrolled: Option<PathBuf>,

    /// Refresh removed-host relay denials here from the primary database.
    #[arg(long, env = "ANASTRO_RELAY_DENIED")]
    relay_denied: Option<PathBuf>,

    /// A file holding one endpoint ID. While the cluster has no users, that
    /// device becomes the first cluster admin (§18.3). Checked until it applies.
    #[arg(long, env = "ANASTRO_BOOTSTRAP_ADMIN_FILE")]
    bootstrap_admin_file: Option<PathBuf>,

    /// Serve the web UI from this directory (`web/dist`) instead of the one
    /// built into this binary: for development.
    #[arg(long, env = "ANASTRO_UI_DIR")]
    ui_dir: Option<PathBuf>,

    /// The key sealing inference account credentials (`inference/kek`, §17.1).
    /// With the token key, turns the inference gateway on.
    #[arg(long, env = "ANASTRO_INFERENCE_KEK_FILE", requires = "token_key_file")]
    inference_kek_file: Option<PathBuf>,

    /// The inference KEK before it (`inference/kek_previous`), while it's
    /// rotated: credentials open with either, and move under the new one.
    #[arg(long, env = "ANASTRO_INFERENCE_PREVIOUS_KEK_FILE")]
    inference_previous_kek_file: Option<PathBuf>,

    /// The key signing gateway tokens (`tokens/signing_key`, §17.4).
    #[arg(long, env = "ANASTRO_TOKEN_KEY_FILE", requires = "inference_kek_file")]
    token_key_file: Option<PathBuf>,

    /// A Codex client configuration replacing the pinned one (§17.5).
    #[arg(long, env = "ANASTRO_CODEX_CONFIG")]
    codex_config: Option<PathBuf>,

    /// The longest personal gateway token, in seconds.
    #[arg(long, env = "ANASTRO_INFERENCE_PERSONAL_MAX", default_value_t = 86400)]
    inference_personal_max: u64,

    /// Mint machine tokens (`inference.policy.allow_machine_tokens`).
    #[arg(long, env = "ANASTRO_INFERENCE_MACHINE_TOKENS", default_value_t = false, action = clap::ArgAction::Set)]
    inference_machine_tokens: bool,

    /// The account kinds orgs may link (`inference.account_kinds`), comma-separated.
    #[arg(long, env = "ANASTRO_INFERENCE_ACCOUNT_KINDS", value_delimiter = ',')]
    inference_account_kinds: Vec<String>,

    /// Let accounts point at plain-http base URLs. Development only.
    #[arg(long, env = "ANASTRO_INFERENCE_ALLOW_HTTP")]
    inference_allow_http: bool,

    /// The anastro-agents sidecar on this node, which runs threads (§14.9).
    /// Without it the thread API answers 503.
    #[arg(long, env = "ANASTRO_AGENTS_URL", requires = "agents_token")]
    agents_url: Option<String>,

    /// Per-boot credential shared with the agents sidecar.
    #[arg(long, env = "ANASTRO_AGENTS_TOKEN", value_parser = agents_token)]
    agents_token: Option<String>,

    /// Unix socket for the agents sidecar: it mints thread tokens here (§17.4).
    /// Whoever can connect is trusted as the sidecar, so only its group may.
    #[arg(long, env = "ANASTRO_AGENTS_SOCKET")]
    agents_socket: Option<PathBuf>,

    /// The key sealing integration credentials (`integrations/kek`, §19):
    /// with it, the GitHub App and 1Password APIs are on.
    #[arg(long, env = "ANASTRO_INTEGRATIONS_KEK_FILE")]
    integrations_kek_file: Option<PathBuf>,

    /// The key before it (`integrations/kek_previous`), while it's rotated:
    /// values open with either, and move under the new one.
    #[arg(long, env = "ANASTRO_INTEGRATIONS_PREVIOUS_KEK_FILE")]
    integrations_previous_kek_file: Option<PathBuf>,

    /// `[integrations.github] enabled`.
    #[arg(long, env = "ANASTRO_GITHUB", default_value_t = false, action = clap::ArgAction::Set)]
    github: bool,

    /// `[integrations.github] require_user_access`.
    #[arg(long, env = "ANASTRO_GITHUB_REQUIRE_USER_ACCESS", default_value_t = false, action = clap::ArgAction::Set)]
    github_require_user_access: bool,

    #[arg(long, env = "ANASTRO_GIT_ENFORCE_BRANCH_PREFIX", default_value_t = false, action = clap::ArgAction::Set)]
    git_enforce_branch_prefix: bool,

    /// `[integrations.mcp] allow_private`: MCP servers may be at internal addresses.
    #[arg(long, env = "ANASTRO_MCP_ALLOW_PRIVATE", default_value_t = false, action = clap::ArgAction::Set)]
    mcp_allow_private: bool,

    /// The cluster's networks, which MCP servers mustn't be at though public.
    #[arg(long, env = "ANASTRO_MCP_CLUSTER_NETWORKS", value_delimiter = ',')]
    mcp_cluster_networks: Vec<String>,

    /// GitHub's API and web URLs (a fake GitHub in development).
    #[arg(long, env = "ANASTRO_GITHUB_API_URL", default_value = anastro_integrations::github::API_URL)]
    github_api_url: String,
    #[arg(long, env = "ANASTRO_GITHUB_WEB_URL", default_value = anastro_integrations::github::WEB_URL)]
    github_web_url: String,

    /// `opd`'s socket (§19.4); with it, secrets come from 1Password.
    #[arg(long, env = "ANASTRO_OPD_SOCKET")]
    opd_socket: Option<PathBuf>,

    /// `secretd`'s socket (§8.2); with it, the cluster secret store is on.
    #[arg(long, env = "ANASTRO_SECRETD_SOCKET")]
    secretd_socket: Option<PathBuf>,

    /// `https://<cloudflare.hooks_hostname>`, where GitHub sends webhooks and
    /// redirects (§11.5, §19.1).
    #[arg(long, env = "ANASTRO_PUBLIC_URL")]
    public_url: Option<String>,

    /// The hooks listener, all the tunnel's hooks hostname reaches (§11.5):
    /// loopback, for this node's `cloudflared`.
    #[arg(long, env = "ANASTRO_HOOKS_LISTEN")]
    hooks_listen: Option<SocketAddr>,

    /// `[threads] default_access` for new threads.
    #[arg(
        long,
        env = "ANASTRO_THREADS_DEFAULT_ACCESS",
        default_value = "supervised"
    )]
    threads_default_access: String,

    /// `[pidurable] steer_grace`: SIGINT to SIGKILL for a bash call whose
    /// caller went away (§14.6).
    #[arg(long, env = "ANASTRO_STEER_GRACE", value_parser = duration)]
    steer_grace: Option<Duration>,

    /// `[threads] archive_after_settled`: archive threads everyone has had
    /// settled this long. Unset: never.
    #[arg(long, env = "ANASTRO_ARCHIVE_AFTER_SETTLED", value_parser = duration)]
    archive_after_settled: Option<Duration>,

    /// `[push.apns]` (§15.7): the operator's APNs key (`.p8`), its team and
    /// key IDs, and the app's bundle ID. Without them phones aren't told.
    #[arg(long, env = "ANASTRO_APNS_KEY_FILE", requires_all = ["apns_team_id", "apns_key_id", "apns_topic"])]
    apns_key_file: Option<PathBuf>,
    #[arg(long, env = "ANASTRO_APNS_TEAM_ID")]
    apns_team_id: Option<String>,
    #[arg(long, env = "ANASTRO_APNS_KEY_ID")]
    apns_key_id: Option<String>,
    #[arg(long, env = "ANASTRO_APNS_TOPIC")]
    apns_topic: Option<String>,

    /// `[auth]` as `machined` renders it, with the recovery key's public half
    /// (§18.9). Without it: the default API key cap, and no recovery.
    #[arg(long, env = "ANASTRO_AUTH_CONFIG")]
    auth_config: Option<PathBuf>,
}

fn inference(args: &Args) -> anyhow::Result<Option<std::sync::Arc<anastro_api::Inference>>> {
    let (Some(kek), Some(token)) = (&args.inference_kek_file, &args.token_key_file) else {
        return Ok(None);
    };
    let read =
        |p: &Path| std::fs::read_to_string(p).with_context(|| format!("reading {}", p.display()));
    let mut kek = anastro_inference::Kek::parse(&read(kek)?).context("inference/kek")?;
    if let Some(path) = &args.inference_previous_kek_file {
        kek = kek.with_previous(
            anastro_inference::Kek::parse(&read(path)?).context("inference/kek_previous")?,
        );
    }
    let signer = anastro_inference::Signer::parse(&read(token)?).context("tokens/signing_key")?;
    let kinds = args
        .inference_account_kinds
        .iter()
        .map(|k| k.parse().map_err(anyhow::Error::msg))
        .collect::<anyhow::Result<_>>()?;
    let mut inf = anastro_api::Inference::new(kek, signer)
        .with_personal_max(std::time::Duration::from_secs(args.inference_personal_max))
        .with_machine_tokens(args.inference_machine_tokens)
        .with_account_kinds(kinds)
        .with_http_base_urls(args.inference_allow_http);
    if let Some(path) = &args.codex_config {
        inf = inf.with_codex(
            anastro_inference::codex::CodexConfig::load(path).map_err(anyhow::Error::msg)?,
        );
    }
    if let Some(url) = &args.agents_url {
        inf = inf.with_agents(anastro_agents_client::Client::new(
            url,
            args.agents_token.as_deref().expect("required by clap"),
        ));
    }
    tracing::info!("inference gateway enabled");
    Ok(Some(std::sync::Arc::new(inf)))
}

fn push(args: &Args) -> anyhow::Result<Option<Arc<anastro_api::push::Apns>>> {
    let (Some(path), Some(team), Some(key_id), Some(topic)) = (
        &args.apns_key_file,
        &args.apns_team_id,
        &args.apns_key_id,
        &args.apns_topic,
    ) else {
        return Ok(None);
    };
    let key =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let apns = anastro_api::push::Apns::new(team, key_id, topic, &key)?;
    tracing::info!(team, key_id, topic, "push notifications through APNs");
    Ok(Some(Arc::new(apns)))
}

fn integrations(
    args: &Args,
) -> anyhow::Result<Option<Arc<anastro_api::cluster::integrations::Integrations>>> {
    use anastro_api::cluster::integrations::{Integrations, PURPOSE};
    let Some(path) = &args.integrations_kek_file else {
        return Ok(None);
    };
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let mut kek =
        anastro_integrations::seal::Kek::parse(&text, PURPOSE).context("integrations/kek")?;
    if let Some(path) = &args.integrations_previous_kek_file {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        kek = kek.with_previous(
            anastro_integrations::seal::Kek::parse(&text, PURPOSE)
                .context("integrations/kek_previous")?,
        );
    }
    use anastro_integrations::mcp::reach::Reach;
    let reach = if args.mcp_allow_private {
        Reach::anywhere()
    } else {
        let nets = args
            .mcp_cluster_networks
            .iter()
            .map(|n| n.parse().map_err(anyhow::Error::msg))
            .collect::<anyhow::Result<_>>()
            .context("ANASTRO_MCP_CLUSTER_NETWORKS")?;
        Reach::public(nets)
    };
    let mut i = Integrations::new(kek)
        .with_public_url(args.public_url.clone())
        .with_git_branch_enforcement(args.git_enforce_branch_prefix)
        .with_mcp_reach(reach);
    if args.github {
        i = i.with_github(
            anastro_integrations::github::Github::new(&args.github_api_url, &args.github_web_url),
            args.github_require_user_access,
        );
    }
    if let Some(socket) = &args.opd_socket {
        i = i.with_opd(anastro_integrations::opd::OpdClient::Socket(socket.clone()));
    }
    tracing::info!(
        github = args.github,
        onepassword = args.opd_socket.is_some(),
        "integrations enabled"
    );
    Ok(Some(Arc::new(i)))
}

pub async fn run(args: Args) -> anyhow::Result<()> {
    let db = match &args.database_url {
        Some(url) => {
            let password = match &args.database_password_file {
                Some(path) => Some(
                    std::fs::read_to_string(path)
                        .with_context(|| format!("reading {}", path.display()))?
                        .trim_end()
                        .to_owned(),
                ),
                None => None,
            };
            let db = anastro_db::connect(url, password.as_deref())
                .await
                .context("connecting to postgres")?;
            if !anastro_db::migrate(&db)
                .await
                .context("running migrations")?
            {
                tracing::warn!(
                    "a Postgres major upgrade is under way: migrations wait until it's over"
                );
                tokio::spawn(migrate_later(db.clone()));
            }
            tracing::info!("database ready");
            if let Some(node) = &args.node_name {
                match anastro_db::machines::interrupt_orphaned_runs(&db, node).await {
                    Ok(0) => {}
                    Ok(n) => {
                        tracing::warn!(runs = n, "marked the bash calls left running interrupted")
                    }
                    Err(e) => tracing::error!(error = %e, "marking the bash calls left running"),
                }
            }
            Some(db)
        }
        None => {
            tracing::warn!("no database configured");
            None
        }
    };

    #[allow(clippy::needless_update)]
    let state = AppState {
        db: db.clone(),
        cluster_id: args.cluster_id.clone(),
        node_operations: args
            .host_dial_socket
            .as_ref()
            .map(|p| p.with_file_name("operations.sock")),
        readiness_file: args.readiness_file.clone(),
        inference: inference(&args)?,
        agents: args
            .agents_url
            .as_ref()
            .map(|url| anastro_api::cluster::threads::Agents {
                client: anastro_agents_client::Client::new(
                    url,
                    args.agents_token.as_deref().expect("required by clap"),
                ),
                default_access: if args.threads_default_access == "full" {
                    anastro_api_types::threads::ThreadAccess::Full
                } else {
                    anastro_api_types::threads::ThreadAccess::Supervised
                },
            }),
        hosts: args.host_dial_socket.clone().map(|socket| {
            std::sync::Arc::new(anastro_api::agent::ViaMachined { socket })
                as std::sync::Arc<dyn anastro_api::agent::HostLink>
        }),
        node_config: args.node_config.clone(),
        operators: args
            .node_config
            .clone()
            .map(anastro_api::follow_operator_keys),
        deployers: args
            .node_config
            .clone()
            .map(anastro_api::follow_deploy_keys),
        ml_dsa: args.node_config.clone().map(anastro_api::follow_ml_dsa),
        // The filesystem is on wherever machined gives apid the lease key.
        workspaces: args.dwfs_lease_key_file.is_some(),
        steer_grace: args.steer_grace,
        archive_after_settled: args.archive_after_settled,
        integrations: integrations(&args)?,
        push: push(&args)?,
        node_name: args.node_name.clone(),
        secrets: args
            .secretd_socket
            .clone()
            .map(anastro_secretd::client::Client::new),
        auth: Arc::new(match &args.auth_config {
            Some(path) => anastro_api::auth::settings::AuthSettings::load(path)
                .with_context(|| format!("reading {}", path.display()))?,
            None => Default::default(),
        }),
        ..Default::default()
    };
    anastro_api::cluster::integrations::spawn(state.clone());
    if let (Some(inf), Some(db)) = (state.inference.clone(), state.db.clone()) {
        anastro_api::cluster::inference::rekey::spawn(inf, db);
    }
    anastro_api::cluster::activity::spawn(state.clone());
    anastro_api::cluster::limit_recovery::spawn(state.clone());
    anastro_api::cluster::inference::usage::spawn(state.clone());
    anastro_api::cluster::assistant::spawn(state.clone());
    anastro_api::cluster::threads::spawn_archive_settled(state.clone());
    anastro_api::push::spawn(state.clone());
    anastro_api::cluster::boards::spawn(state.clone());
    let app = anastro_api::app(
        state.clone(),
        ServeOptions {
            ui_dir: args.ui_dir,
        },
    );
    let hooks = match args.hooks_listen {
        Some(addr) => {
            let listener = tokio::net::TcpListener::bind(addr)
                .await
                .with_context(|| format!("binding the hooks listener {addr}"))?;
            let app = anastro_api::hooks::app(state.clone(), args.node_config.clone());
            tracing::info!(%addr, "serving the tunnel's hooks hostname");
            Some(tokio::spawn(async move {
                if let Err(e) = axum::serve(listener, app).await {
                    tracing::error!(error = %e, "serving the hooks listener");
                }
            }))
        }
        None => None,
    };

    if let Some(db) = &db {
        if let (Some(name), Some(id_file)) = (&args.node_name, &args.node_id_file) {
            crate::enrollment::register_node(db.clone(), name.clone(), id_file.clone());
            tokio::spawn(anastro_api::cluster::integrations::record_reader(
                db.clone(),
                name.clone(),
                id_file.clone(),
            ));
        }
        if let Some(name) = &args.node_name {
            tokio::spawn(anastro_db::hardware::publish_loop(
                db.clone(),
                Some(name.clone()),
                args.hardware_report.clone(),
                args.hardware_request.clone(),
            ));
        }
        crate::enrollment::follow(crate::enrollment::Follow {
            db: db.clone(),
            identities_file: args.identities_file.clone(),
            relay_file: args.relay_enrolled.clone(),
            denied_file: args.relay_denied.clone(),
            node_config: args.node_config.clone(),
            bootstrap_admin_file: args.bootstrap_admin_file.clone(),
        });
    }

    let control = match (&args.control_socket, &db) {
        (Some(path), Some(db)) => {
            let listener = bind_private(path)?;
            tracing::info!(socket = %path.display(), "taking pause and repoint requests from machined");
            Some(tokio::spawn(anastro_db::control::serve(
                listener,
                db.clone(),
            )))
        }
        _ => None,
    };

    let forwarded = match &args.socket {
        Some(path) => {
            let listener = bind_private(path)?;
            tracing::info!(socket = %path.display(), "serving anastro/api/1 streams from machined");
            Some(tokio::spawn(iroh::serve_forwarded(listener, app.clone())))
        }
        None => None,
    };

    let dwfs = match (&args.dwfs_socket, &db) {
        (Some(path), Some(db)) => {
            let signer = match &args.dwfs_lease_key_file {
                Some(file) => Some(Arc::new(LeaseSigner::load(file)?)),
                None => {
                    tracing::warn!("no lease-signing key: dwfs/1 grants no leases");
                    None
                }
            };
            let (store, credentials) = match (&args.dwfs_config, &args.dwfs_secrets) {
                // A store that won't open leaves dwfs/1 without store access
                // (leases carry no credentials, PresignPuts answers 503)
                // rather than the API down.
                (Some(config), Some(secrets)) => match DwfsConfig::load(config).and_then(|d| {
                    Ok((
                        d.object_store(secrets)?,
                        d.credentials(secrets)?,
                        d.store_name,
                    ))
                }) {
                    Ok((store, credentials, name)) => {
                        tracing::info!(store = name, "dwfs/1 mints runners' store access");
                        (Some(store), Some(credentials))
                    }
                    Err(e) => {
                        tracing::error!(error = format!("{e:#}"), "opening the workspaces store");
                        (None, None)
                    }
                },
                _ => (
                    args.dwfs_local_store
                        .clone()
                        .map(|dir| Arc::new(LocalStore::new(dir)) as Arc<dyn ObjectStore>),
                    None,
                ),
            };
            let state = DwfsState {
                db: db.clone(),
                signer,
                timing: LeaseTiming {
                    ttl: args.dwfs_lease_ttl,
                    renew_every: args.dwfs_lease_renew_every,
                    pause_after: args.dwfs_lease_pause_after,
                },
                credentials,
                store,
                links: Some(Arc::new(anastro_api::dwfs::ThreadLinks)),
            };
            let listener = bind_private(path)?;
            tracing::info!(socket = %path.display(), "serving dwfs/1 streams from machined");
            Some(tokio::spawn(iroh::serve_forwarded(
                listener,
                anastro_api::dwfs_app(state),
            )))
        }
        _ => None,
    };

    let agents = match &args.agent_socket {
        Some(path) => {
            let listener = bind_private(path)?;
            tracing::info!(socket = %path.display(), "serving anastro/agent/1 streams from machined");
            // Open to any endpoint (a new host agent isn't known yet), so
            // bounded: a connection budget, and no stalled headers or writes.
            let admission = iroh::HttpAdmission::new(
                Arc::new(tokio::sync::Semaphore::new(1024)),
                Duration::from_secs(10),
                Duration::from_secs(60),
                |_| true,
            );
            Some(tokio::spawn(iroh::serve_forwarded_admitted(
                listener,
                anastro_api::agent::app(state),
                admission,
            )))
        }
        None => None,
    };

    let sidecar = match &args.agents_socket {
        Some(path) => {
            let listener = bind_shared(path)?;
            tracing::info!(socket = %path.display(), "serving the agents sidecar");
            let app = app
                .clone()
                .layer(axum::Extension(anastro_api::auth::AgentsSocket));
            Some(tokio::spawn(async move {
                if let Err(e) = axum::serve(listener, app).await {
                    tracing::error!(error = %e, "serving the agents sidecar");
                }
            }))
        }
        None => None,
    };

    let listener = tokio::net::TcpListener::bind(args.listen)
        .await
        .with_context(|| format!("binding {}", args.listen))?;
    tracing::info!(addr = %args.listen, "apid listening; docs at /api/docs");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(crate::shutdown_signal())
    .await?;
    for task in [forwarded, agents, control, dwfs, sidecar, hooks]
        .into_iter()
        .flatten()
    {
        task.abort();
    }
    Ok(())
}

/// Run the migrations a major upgrade held back, once it's over (§6.5).
async fn migrate_later(db: anastro_db::Db) {
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(15)).await;
        match anastro_db::migrate(&db).await {
            Ok(true) => {
                tracing::info!("migrations are up to date");
                return;
            }
            Ok(false) => {}
            Err(e) => tracing::error!(error = %e, "running migrations"),
        }
    }
}

fn duration(s: &str) -> Result<Duration, String> {
    humantime::parse_duration(s).map_err(|e| e.to_string())
}

fn agents_token(s: &str) -> Result<String, String> {
    if s.len() >= 32 && s.bytes().all(|b| b.is_ascii_graphic()) {
        Ok(s.to_owned())
    } else {
        Err("must be at least 32 printable ASCII characters".into())
    }
}

/// A Unix socket in a directory only apid and the agents sidecar can enter
/// (the directory's mode and group decide; the socket itself is open).
fn bind_shared(path: &Path) -> anyhow::Result<tokio::net::UnixListener> {
    let listener = bind_private(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666))?;
    }
    Ok(listener)
}

/// A Unix socket only apid's user and root can reach.
fn bind_private(path: &Path) -> anyhow::Result<tokio::net::UnixListener> {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("removing {}", path.display())),
    }
    let listener = tokio::net::UnixListener::bind(path)
        .with_context(|| format!("binding {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(listener)
}
