//! `anastrod`: the multi-call control-plane binary. Each role runs as its own systemd unit (§16.1).

mod apid;
mod enrollment;
mod hostagent;
mod machined;
mod relay;
mod schedd;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "anastrod", version, about = "Anastro control-plane daemon")]
struct Cli {
    /// Emit JSON logs.
    #[arg(long, global = true, env = "ANASTRO_LOG_JSON")]
    log_json: bool,

    #[command(subcommand)]
    role: Role,
}

#[derive(Subcommand)]
enum Role {
    /// Cluster API, dwfs/1, inference gateway and UI.
    Apid(Box<apid::Args>),
    /// Node API, config apply, service supervision, upgrades.
    Machined(Box<machined::Args>),
    /// Scheduler, reconcilers, DWFS GC and repacking (leader only).
    Schedd(schedd::Args),
    /// Holds the cluster KEK; decrypts secrets for local consumers.
    Secretd,
    /// Built-in DWFS key provider.
    Keyd(anastro_keyd::Args),
    /// 1Password resolver: reads and saves project secrets with the org's
    /// service account tokens, for apid only (§19.4).
    Opd(Box<anastro_integrations::opd::server::Args>),
    /// iroh relay for enrolled endpoints, behind Cloudflare Tunnel (§11.3).
    Relay(relay::Args),
    /// Worker host agent: runs machines as Cloud Hypervisor microVMs (§2.3).
    Hostagent(Box<anastro_hostagent::Args>),
    /// DWFS runner: mounts machines' workspaces with FUSE (§13.2).
    Dwfsd(Box<anastro_dwfsd::Args>),
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    anastro_telemetry::init(cli.log_json);
    // reqwest is built with `rustls-no-provider` (anastroctl picks ring), and
    // features are shared across the workspace: every client needs a provider.
    let _ = rustls::crypto::ring::default_provider().install_default();

    match cli.role {
        Role::Apid(args) => apid::run(*args).await,
        Role::Relay(args) => relay::run(args).await,
        Role::Machined(args) => machined::run(*args).await,
        Role::Keyd(args) => anastro_keyd::run(args, shutdown_signal()).await,
        Role::Schedd(args) => schedd::run(args).await,
        Role::Hostagent(args) => anastro_hostagent::run(*args).await,
        Role::Opd(args) => anastro_integrations::opd::server::run(*args).await,
        Role::Dwfsd(args) => anastro_dwfsd::run(*args).await,
        other => {
            let name = match other {
                Role::Secretd => "secretd",
                Role::Apid(_)
                | Role::Relay(_)
                | Role::Machined(_)
                | Role::Keyd(_)
                | Role::Schedd(_)
                | Role::Hostagent(_)
                | Role::Opd(_)
                | Role::Dwfsd(_) => {
                    unreachable!()
                }
            };
            anyhow::bail!("role `{name}` is not implemented yet")
        }
    }
}

/// Resolves on Ctrl-C or SIGTERM.
pub async fn shutdown_signal() {
    let ctrl_c = tokio::signal::ctrl_c();
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("install SIGTERM handler");
        tokio::select! {
            _ = ctrl_c => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    let _ = ctrl_c.await;
}
