use std::net::SocketAddr;
use std::path::PathBuf;

use anastro_iroh_transport::{Enrolled, Relay};
use anyhow::Context;

#[derive(clap::Args)]
pub struct Args {
    /// Plain-HTTP listen address on the private network. cloudflared terminates
    /// TLS for this node's relay hostname and forwards here.
    #[arg(long, env = "ANASTRO_RELAY_LISTEN", default_value = "127.0.0.1:3340")]
    listen: SocketAddr,

    /// Endpoints allowed to use the relay (same file as apid's `--iroh-enrolled`).
    #[arg(long, env = "ANASTRO_IROH_ENROLLED")]
    enrolled: PathBuf,

    /// The config's operator keys, as machined renders them: allowed too.
    #[arg(long, env = "ANASTRO_RELAY_OPERATORS")]
    operators: Option<PathBuf>,
}

pub async fn run(args: Args) -> anyhow::Result<()> {
    let mut allowed = Enrolled::watch_file(args.enrolled);
    if let Some(operators) = args.operators {
        allowed = allowed.union(Enrolled::watch_file(operators));
    }
    let relay = Relay::spawn(args.listen, allowed)
        .await
        .with_context(|| format!("starting relay on {}", args.listen))?;
    tracing::info!(addr = ?relay.http_addr(), "relay listening");
    crate::shutdown_signal().await;
    relay.shutdown().await
}
