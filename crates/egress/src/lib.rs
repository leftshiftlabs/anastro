//! The machines' egress proxy and package firewall (`docs/package-firewall.md`).
//!
//! On a Linux worker the host agent's nftables rules send every new TCP
//! connection a machine opens to port 80 or 443 here (`anastrod egress`, its
//! own unit, so a host agent restart doesn't cut machines' connections). It
//! reads the hostname the client asks for (the TLS ClientHello's SNI, or the
//! HTTP `Host`), logs it for the machine, and passes the connection on to
//! where it was going, byte for byte, without decrypting it. For the public
//! package registries' hostnames ([`REGISTRY_HOSTS`]) it terminates TLS
//! instead, with a certificate from the machine's own CA ([`ca`]), and serves
//! the request itself: versions OSV reports as malware and versions newer
//! than the cooldown are left out of metadata, and malware downloads are
//! refused ([`firewall`]).
//!
//! QUIC (UDP 443) isn't proxied: the rules queue only its handshake packets
//! here, to read the hostname from the first ([`quic`]). Those for the
//! registries are dropped, so the client falls back to TCP and is checked;
//! the rest go out as they came.

pub mod ca;
mod cargo;
pub mod firewall;
mod gems;
mod golang;
mod maven;
mod npm;
mod osv;
mod pypi;
pub mod quic;
pub mod report;
pub mod sniff;

#[cfg(target_os = "linux")]
mod proxy;

use std::net::Ipv4Addr;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// The registries' hostnames whose connections are decrypted and checked.
/// Fixed here, not configured: a machine's CA is constrained to these names
/// ([`ca`]). One whose CA predates a name passes that name unchecked until
/// it boots again, with a new CA.
pub const REGISTRY_HOSTS: &[&str] = &[
    "registry.npmjs.org",
    "registry.npmjs.com",
    "registry.yarnpkg.com",
    "pypi.org",
    "files.pythonhosted.org",
    "index.crates.io",
    "static.crates.io",
    "proxy.golang.org",
    "rubygems.org",
    "index.rubygems.org",
    "repo.maven.apache.org",
    "repo1.maven.org",
];

/// Outer SNI names of Encrypted Client Hello providers. A connection naming
/// one hides the name it's really for, so it's refused.
pub const ECH_PUBLIC_NAMES: &[&str] = &["cloudflare-ech.com"];

/// The port the host agent's rules redirect to, on the bridge's address.
pub const PORT: u16 = 7449;

/// The netfilter queue the host agent's rules send machines' QUIC
/// handshakes to ([`quic`]).
pub const QUIC_QUEUE: u16 = 7449;

/// What the host agent writes for the proxy: the machines on the bridge.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Machines {
    pub machines: Vec<Machine>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Machine {
    pub id: Uuid,
    pub ip: Ipv4Addr,
    /// Its CA (certificate, then key, PEM), when the running VM trusts it and
    /// the firewall is on for it. Without it, its registry connections pass
    /// through unchecked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca: Option<String>,
}

#[derive(Debug, Clone, clap::Args)]
pub struct Args {
    /// The machines' network; the proxy listens on the host's (first)
    /// address in it.
    #[arg(long, env = "ANASTRO_MACHINE_NETWORK", default_value = "10.213.0.0/16")]
    pub machine_network: String,

    #[arg(long, env = "ANASTRO_EGRESS_PORT", default_value_t = PORT)]
    pub port: u16,

    /// Written by the host agent ([`Machines`]).
    #[arg(
        long,
        env = "ANASTRO_EGRESS_MACHINES",
        default_value = "/var/lib/anastro-hostagent/egress.json"
    )]
    pub machines: PathBuf,

    /// The host agent's socket for what the firewall refused ([`report`]).
    #[arg(
        long,
        env = "ANASTRO_EGRESS_REPORT",
        default_value = "/var/lib/anastro-hostagent/egress-report.sock"
    )]
    pub report: PathBuf,

    #[command(flatten)]
    pub firewall: firewall::Args,
}

pub async fn run(args: Args) -> anyhow::Result<()> {
    #[cfg(target_os = "linux")]
    {
        proxy::run(args).await
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = args;
        anyhow::bail!("the egress proxy runs on Linux workers")
    }
}

/// `host` (lowercase, no port) is one of [`REGISTRY_HOSTS`].
pub fn registry(host: &str) -> Option<&'static str> {
    REGISTRY_HOSTS.iter().copied().find(|h| *h == host)
}
