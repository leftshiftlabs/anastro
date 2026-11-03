use std::net::SocketAddr;
use std::path::PathBuf;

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

    /// iroh endpoint address (UDP). Serves the cluster API as `anastro/api/1` (§5.2).
    #[arg(long, env = "ANASTRO_IROH_LISTEN", requires = "iroh_key")]
    iroh_listen: Option<SocketAddr>,

    /// The node's iroh secret key, created on first start. Its endpoint ID is
    /// written next to it with an `.id` extension.
    #[arg(long, env = "ANASTRO_IROH_KEY")]
    iroh_key: Option<PathBuf>,

    /// This node's home relay (`node.iroh.relay_url`, §11.3). Pinned, so the
    /// node's address is static: endpoint ID + this URL.
    #[arg(long, env = "ANASTRO_HOME_RELAY")]
    home_relay: Option<iroh::RelayUrl>,

    /// Endpoints allowed to connect over iroh (one ID per line, root-owned,
    /// followed for changes). Checked after the TLS handshake, before any request.
    #[arg(long, env = "ANASTRO_IROH_ENROLLED")]
    iroh_enrolled: Option<PathBuf>,

    /// Accept any iroh peer. Local development only.
    #[arg(long, conflicts_with = "iroh_enrolled")]
    iroh_allow_any: bool,

    /// Serve the web UI from this directory.
    #[arg(long, env = "ANASTRO_UI_DIR")]
    ui_dir: Option<PathBuf>,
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
            let pool = anastro_db::connect(url, password.as_deref())
                .await
                .context("connecting to postgres")?;
            anastro_db::migrate(&pool)
                .await
                .context("running migrations")?;
            tracing::info!("database ready");
            Some(pool)
        }
        None => {
            tracing::warn!("no database configured");
            None
        }
    };

    let app = anastro_api::app(
        AppState { db },
        ServeOptions {
            ui_dir: args.ui_dir,
        },
    );

    let iroh_router = match (args.iroh_listen, &args.iroh_key) {
        (Some(addr), Some(key_path)) => {
            let key = iroh::load_or_create_key(key_path)?;
            let id = key.public();
            std::fs::write(key_path.with_extension("id"), format!("{id}\n"))
                .context("writing endpoint id")?;
            let enrolled = match (&args.iroh_enrolled, args.iroh_allow_any) {
                (Some(path), _) => Some(iroh::Enrolled::watch_file(path.clone())),
                (None, true) => {
                    tracing::warn!("--iroh-allow-any: accepting every iroh peer");
                    None
                }
                (None, false) => anyhow::bail!(
                    "--iroh-listen needs --iroh-enrolled <file> (or --iroh-allow-any for local development)"
                ),
            };
            let opts = iroh::Options {
                listen: Some(addr),
                relays: args.home_relay.iter().cloned().collect(),
                enrolled: enrolled.clone(),
            };
            let endpoint = iroh::bind(key, &opts)
                .await
                .context("binding iroh endpoint")?;
            tracing::info!(%addr, endpoint_id = %id, home_relay = ?args.home_relay, "serving anastro/api/1 over iroh");
            Some(iroh::serve(endpoint, iroh::API_ALPN, app.clone(), enrolled))
        }
        _ => None,
    };

    let listener = tokio::net::TcpListener::bind(args.listen)
        .await
        .with_context(|| format!("binding {}", args.listen))?;
    tracing::info!(addr = %args.listen, "apid listening; docs at /api/docs");
    axum::serve(listener, app)
        .with_graceful_shutdown(crate::shutdown_signal())
        .await?;
    if let Some(router) = iroh_router {
        router.shutdown().await.ok();
    }
    Ok(())
}
