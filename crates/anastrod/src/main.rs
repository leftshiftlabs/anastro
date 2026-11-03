//! `anastrod`: the multi-call control-plane binary. Each role runs as its own systemd unit (§16.1).

mod apid;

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
    Apid(apid::Args),
    /// Node API, config apply, service supervision, upgrades.
    Machined,
    /// Scheduler, reconcilers, DWFS GC and repacking (leader only).
    Schedd,
    /// Holds the cluster KEK; decrypts secrets for local consumers.
    Secretd,
    /// Built-in DWFS key provider.
    Keyd,
    /// 1Password resolver.
    Opd,
    /// Self-hosted iroh relay.
    Relay,
    /// Worker host agent.
    Hostagent,
    /// DWFS runner engine.
    Dwfsd,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    anastro_telemetry::init(cli.log_json);

    match cli.role {
        Role::Apid(args) => apid::run(args).await,
        other => {
            let name = match other {
                Role::Machined => "machined",
                Role::Schedd => "schedd",
                Role::Secretd => "secretd",
                Role::Keyd => "keyd",
                Role::Opd => "opd",
                Role::Relay => "relay",
                Role::Hostagent => "hostagent",
                Role::Dwfsd => "dwfsd",
                Role::Apid(_) => unreachable!(),
            };
            anyhow::bail!("role `{name}` is not implemented yet")
        }
    }
}
