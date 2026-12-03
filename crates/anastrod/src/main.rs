//! `anastrod`: the multi-call control-plane binary. Each role runs as its own systemd unit (§16.1).

mod apid;
mod enrollment;
mod hostagent;
mod machined;
mod objects;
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
    /// Holds the cluster KEK; serves the cluster secret store to local
    /// consumers (§8.2).
    Secretd(anastro_secretd::Args),
    /// Built-in DWFS key provider.
    Keyd(anastro_keyd::Args),
    /// 1Password resolver: reads and saves project secrets with the org's
    /// service account tokens, for apid only (§19.4).
    Opd(Box<anastro_integrations::opd::server::Args>),
    /// iroh relay for enrolled endpoints, behind Cloudflare Tunnel (§11.3).
    Relay(relay::Args),
    /// Worker host agent: runs machines as Cloud Hypervisor microVMs (§2.3).
    Hostagent(Box<anastro_hostagent::Args>),
    /// Machines' egress proxy and package firewall, beside the host agent
    /// (`docs/package-firewall.md`).
    Egress(Box<anastro_egress::Args>),
    /// DWFS runner: mounts workspaces with Linux FUSE or macOS NFS (§13.2).
    Dwfsd(Box<anastro_dwfsd::Args>),
    /// Gateway in front of Garage for a `garage` workspaces store (§12.5).
    Objects(Box<anastro_objects::Args>),
    /// Garage's data directory on `node.storage.objects_disk`, before Garage
    /// starts (§12.5).
    ObjectsPrepare(anastro_objects::PrepareArgs),
    /// Persist the booted release floor after systemd has blessed this boot.
    BlessRelease {
        #[arg(long)]
        current_metadata: std::path::PathBuf,
        #[arg(long)]
        floor: std::path::PathBuf,
        #[arg(long)]
        booted_uki: std::path::PathBuf,
    },
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    #[cfg(target_os = "linux")]
    if let Role::Hostagent(args) = &cli.role {
        let preparation = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        preparation.block_on(anastro_hostagent::prepare_linux_storage(args))?;
        drop(preparation);
        anastro_hostagent::lock_linux_storage(args)?;
    }

    anastro_telemetry::init(cli.log_json);
    // aws-lc-rs, which offers the post-quantum hybrid X25519MLKEM768 first.
    // reqwest is built with `rustls-no-provider`, and iroh-relay's server
    // feature also compiles in ring, so rustls can't pick one on its own.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(run(cli.role))
}

async fn run(role: Role) -> anyhow::Result<()> {
    match role {
        Role::Apid(args) => apid::run(*args).await,
        Role::Relay(args) => relay::run(args).await,
        Role::Machined(args) => machined::run(*args).await,
        Role::Keyd(args) => anastro_keyd::run(args, shutdown_signal()).await,
        Role::Schedd(args) => schedd::run(args).await,
        Role::Hostagent(args) => anastro_hostagent::run(*args).await,
        Role::Egress(args) => anastro_egress::run(*args).await,
        Role::Opd(args) => anastro_integrations::opd::server::run(*args).await,
        Role::Dwfsd(args) => anastro_dwfsd::run(*args).await,
        Role::Objects(args) => anastro_objects::run(*args).await,
        Role::ObjectsPrepare(args) => anastro_objects::prepare(args).await,
        Role::Secretd(args) => anastro_secretd::run(args, shutdown_signal()).await,
        Role::BlessRelease {
            current_metadata,
            floor,
            booted_uki,
        } => anastro_api::node::bless_release(&current_metadata, &floor, &booted_uki),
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

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    /// clap checks a command's definition only in debug builds, as it's
    /// parsed: a clash in any role's arguments would stop that service.
    #[test]
    fn every_role_parses() {
        super::Cli::command().debug_assert();
    }
}
