use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anastro_api::{AppState, ServeOptions};
use anastro_iroh_transport as iroh;
use anyhow::Context;

#[derive(clap::Args)]
pub struct Args {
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

    /// Write every enrolled endpoint and who it is here, for `machined` (§11.4).
    #[arg(long, env = "ANASTRO_IDENTITIES_FILE")]
    identities_file: Option<PathBuf>,

    /// Write the enrolled endpoints here for the local relay (§11.4).
    #[arg(long, env = "ANASTRO_RELAY_ENROLLED")]
    relay_enrolled: Option<PathBuf>,

    /// A file holding one endpoint ID. While the cluster has no users, that
    /// device becomes the first cluster admin (§18.3). Checked until it applies.
    #[arg(long, env = "ANASTRO_BOOTSTRAP_ADMIN_FILE")]
    bootstrap_admin_file: Option<PathBuf>,

    /// Serve the web UI from this directory.
    #[arg(long, env = "ANASTRO_UI_DIR")]
    ui_dir: Option<PathBuf>,

    /// The anastro-agents sidecar on this node, which runs threads (§14.9).
    /// Without it the thread API answers 503.
    #[arg(long, env = "ANASTRO_AGENTS_URL")]
    agents_url: Option<String>,

    /// Unix socket for the agents sidecar: it mints thread tokens here (§17.4).
    /// Whoever can connect is trusted as the sidecar, so only its group may.
    #[arg(long, env = "ANASTRO_AGENTS_SOCKET")]
    agents_socket: Option<PathBuf>,

    /// `[threads] default_access` for new threads.
    #[arg(
        long,
        env = "ANASTRO_THREADS_DEFAULT_ACCESS",
        default_value = "supervised"
    )]
    threads_default_access: String,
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
            Some(db)
        }
        None => {
            tracing::warn!("no database configured");
            None
        }
    };

    let app = anastro_api::app(
        AppState {
            db: db.clone(),
            agents: args
                .agents_url
                .as_ref()
                .map(|url| anastro_api::cluster::threads::Agents {
                    client: anastro_agents_client::Client::new(url),
                    default_access: if args.threads_default_access == "full" {
                        anastro_api_types::threads::ThreadAccess::Full
                    } else {
                        anastro_api_types::threads::ThreadAccess::Supervised
                    },
                }),
        },
        ServeOptions {
            ui_dir: args.ui_dir,
        },
    );

    if let Some(db) = &db {
        if let (Some(name), Some(id_file)) = (&args.node_name, &args.node_id_file) {
            crate::enrollment::register_node(db.clone(), name.clone(), id_file.clone());
        }
        crate::enrollment::follow(crate::enrollment::Follow {
            db: db.clone(),
            identities_file: args.identities_file.clone(),
            relay_file: args.relay_enrolled.clone(),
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

    let agents = match &args.agents_socket {
        Some(path) => {
            let listener = bind_shared(path)?;
            tracing::info!(socket = %path.display(), "serving the agents sidecar");
            let app = app
                .clone()
                .layer(axum::Extension(anastro_api::auth::AgentsSocket));
            Some(tokio::spawn(
                async move { axum::serve(listener, app).await },
            ))
        }
        None => None,
    };

    let listener = tokio::net::TcpListener::bind(args.listen)
        .await
        .with_context(|| format!("binding {}", args.listen))?;
    tracing::info!(addr = %args.listen, "apid listening; docs at /api/docs");
    axum::serve(listener, app)
        .with_graceful_shutdown(crate::shutdown_signal())
        .await?;
    for task in [forwarded, control].into_iter().flatten() {
        task.abort();
    }
    if let Some(task) = agents {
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
