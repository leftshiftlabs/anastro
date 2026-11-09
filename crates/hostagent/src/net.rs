//! The machines' network (§2.3, §9.6): one bridge per host with the host's
//! address on it, a tap per machine on an isolated bridge port, an address per
//! machine from the host's range, and NAT out of the host's uplink.
//!
//! A machine reaches the internet and nothing else: not another machine
//! (isolated ports, and no forwarding back onto the bridge), not the host
//! (only replies to what the host started), not private ranges (the cluster's
//! network included), and only from its own MAC and address. Inbound
//! traffic reaches machines through `apid` and the host agent, not over IP.
//! The rules are one nftables table per family, replaced as a whole.

use std::net::Ipv4Addr;
use std::str::FromStr;

use anyhow::{Context, bail};
use uuid::Uuid;

const TABLE: &str = "anastro-machines";

/// Never reachable from a machine, whatever the host's routes say.
pub const DEFAULT_DENY: &[&str] = &[
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "100.64.0.0/10",
    "169.254.0.0/16",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cidr {
    pub addr: Ipv4Addr,
    pub prefix: u8,
}

impl FromStr for Cidr {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> anyhow::Result<Self> {
        let (addr, prefix) = s.split_once('/').context("expected <address>/<prefix>")?;
        let addr: Ipv4Addr = addr.parse().with_context(|| format!("{s}: address"))?;
        let prefix: u8 = prefix.parse().with_context(|| format!("{s}: prefix"))?;
        if prefix > 30 {
            bail!("{s}: prefix too long");
        }
        let mask = u32::MAX << (32 - prefix);
        Ok(Self {
            addr: Ipv4Addr::from(u32::from(addr) & mask),
            prefix,
        })
    }
}

impl std::fmt::Display for Cidr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.addr, self.prefix)
    }
}

impl Cidr {
    pub fn mask(&self) -> Ipv4Addr {
        Ipv4Addr::from(u32::MAX << (32 - self.prefix))
    }

    /// The `n`th address; 1 is the host's.
    pub fn nth(&self, n: u32) -> Option<Ipv4Addr> {
        let size = 1u64 << (32 - self.prefix);
        (u64::from(n) < size - 1).then(|| Ipv4Addr::from(u32::from(self.addr) + n))
    }

    /// How many machines fit: all but the network, the host and broadcast.
    pub fn slots(&self) -> u32 {
        ((1u64 << (32 - self.prefix)) - 3) as u32
    }
}

#[derive(Debug, Clone)]
pub struct Network {
    pub bridge: String,
    pub cidr: Cidr,
    pub dns: Vec<Ipv4Addr>,
    /// Destinations machines may never reach.
    pub deny: Vec<String>,
    /// Who opens the taps (the user `cloud-hypervisor` runs as).
    pub tap_user: Option<String>,
}

/// One machine's place on the bridge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Port {
    pub tap: String,
    pub mac: String,
    pub ip: Ipv4Addr,
}

impl Network {
    pub fn gateway(&self) -> Ipv4Addr {
        self.cidr.nth(1).expect("a /30 or larger")
    }

    /// Machine slots start at 1; slot `n` is the `n + 1`th address. The
    /// tap is named after the machine, so a live move finds it under the
    /// same name on any host (§9.6); `tap` keeps an older name.
    pub fn port(&self, slot: u32, id: Uuid, tap: Option<&str>) -> Option<Port> {
        Some(Port {
            tap: tap.map_or_else(|| tap_name(id), str::to_owned),
            mac: mac(id),
            ip: self.cidr.nth(slot + 1)?,
        })
    }

    /// The kernel's own `ip=` autoconfiguration (address, gateway, mask,
    /// hostname, device, no DHCP, and DNS servers), and the same hostname and
    /// DNS servers for the guest's init, which writes them into the root
    /// (`anastro.hostname`, `anastro.dns`).
    pub fn cmdline(&self, port: &Port, hostname: &str) -> String {
        let dns: Vec<String> = self.dns.iter().take(2).map(ToString::to_string).collect();
        let mut s = format!(
            "ip={}::{}:{}:{hostname}:eth0:off",
            port.ip,
            self.gateway(),
            self.cidr.mask()
        );
        for d in &dns {
            s.push(':');
            s.push_str(d);
        }
        s.push_str(&format!(" anastro.hostname={hostname}"));
        if !dns.is_empty() {
            s.push_str(&format!(" anastro.dns={}", dns.join(",")));
        }
        s
    }

    /// Both tables, for `nft -f`.
    pub fn ruleset(&self, ports: &[Port]) -> String {
        let br = &self.bridge;
        let cidr = self.cidr;
        let mut s =
            format!("table inet {TABLE}\ndelete table inet {TABLE}\ntable inet {TABLE} {{\n");
        s += &format!(
            "  chain input {{\n    type filter hook input priority -5; policy accept;\n    iifname \"{br}\" ct state established,related accept\n    iifname \"{br}\" drop\n  }}\n"
        );
        s += &format!(
            "  chain forward {{\n    type filter hook forward priority -5; policy accept;\n    oifname \"{br}\" ct state established,related accept\n    oifname \"{br}\" drop\n"
        );
        if !self.deny.is_empty() {
            s += &format!(
                "    iifname \"{br}\" ip daddr {{ {} }} drop\n",
                self.deny.join(", ")
            );
        }
        s += &format!(
            "    iifname \"{br}\" ip saddr != {cidr} drop\n    iifname \"{br}\" meta nfproto ipv6 drop\n  }}\n"
        );
        // The machines' traffic, not the host's own from its address on the bridge.
        let host = self.gateway();
        s += &format!(
            "  chain postrouting {{\n    type nat hook postrouting priority srcnat; policy accept;\n    ip saddr {cidr} ip saddr != {host} oifname != \"{br}\" masquerade\n  }}\n}}\n"
        );
        s += &format!(
            "table bridge {TABLE}\ndelete table bridge {TABLE}\ntable bridge {TABLE} {{\n"
        );
        // Frames between two machines' ports: never.
        s += "  chain forward {\n    type filter hook forward priority 0; policy drop;\n  }\n";
        // Frames to the host: only from a machine's own MAC and address.
        s += "  chain input {\n    type filter hook input priority 0; policy accept;\n";
        for p in ports {
            let (tap, mac, ip) = (&p.tap, &p.mac, p.ip);
            s += &format!(
                "    iifname \"{tap}\" ether saddr {mac} ip saddr {ip} accept\n    iifname \"{tap}\" ether saddr {mac} arp saddr ether {mac} arp saddr ip {ip} accept\n"
            );
        }
        s += "    iifname \"antap*\" drop\n  }\n}\n";
        s
    }
}

/// Every host's bridge has this MAC, so a guest that live-moves finds its
/// gateway where its ARP cache says (§9.6). Each bridge is its own segment.
pub const BRIDGE_MAC: &str = "02:a5:7a:00:00:01";

/// `antap` and the last 40 bits of the machine's ID: the longest name a
/// link may have.
pub fn tap_name(id: Uuid) -> String {
    format!("antap{}", &id.simple().to_string()[22..])
}

/// A locally administered unicast MAC from the machine's ID.
pub fn mac(id: Uuid) -> String {
    let b = id.as_bytes();
    format!(
        "02:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        b[11], b[12], b[13], b[14], b[15]
    )
}

#[cfg(target_os = "linux")]
mod linux {
    use tokio::process::Command;

    use super::{Network, Port};
    use crate::command;

    impl Network {
        /// The bridge with the host's address, forwarding on. Idempotent.
        pub async fn up(&self) -> anyhow::Result<()> {
            let br = &self.bridge;
            if !link_exists(br).await {
                command(Command::new("ip").args(["link", "add", br, "type", "bridge"])).await?;
            }
            let addr = format!("{}/{}", self.gateway(), self.cidr.prefix);
            let have = Command::new("ip")
                .args(["-4", "-o", "addr", "show", "dev", br])
                .output()
                .await?;
            if !String::from_utf8_lossy(&have.stdout).contains(&format!(" {addr} ")) {
                command(Command::new("ip").args(["addr", "replace", &addr, "dev", br])).await?;
            }
            command(Command::new("ip").args(["link", "set", br, "address", super::BRIDGE_MAC]))
                .await?;
            no_link_local(br).await?;
            command(Command::new("ip").args(["link", "set", br, "up"])).await?;
            std::fs::write("/proc/sys/net/ipv4/ip_forward", "1\n")?;
            Ok(())
        }

        /// The machine's tap, on an isolated port of the bridge. Idempotent.
        pub async fn add_tap(&self, port: &Port) -> anyhow::Result<()> {
            let tap = &port.tap;
            if !link_exists(tap).await {
                let mut cmd = Command::new("ip");
                cmd.args(["tuntap", "add", "dev", tap, "mode", "tap"]);
                if let Some(user) = &self.tap_user {
                    cmd.args(["user", user]);
                }
                command(&mut cmd).await?;
            }
            no_link_local(tap).await?;
            command(Command::new("ip").args(["link", "set", tap, "master", &self.bridge])).await?;
            command(Command::new("bridge").args(["link", "set", "dev", tap, "isolated", "on"]))
                .await?;
            command(Command::new("ip").args(["link", "set", tap, "up"])).await
        }

        pub async fn del_tap(&self, tap: &str) -> anyhow::Result<()> {
            if link_exists(tap).await {
                command(Command::new("ip").args(["link", "del", tap])).await?;
            }
            Ok(())
        }

        pub async fn apply(&self, ports: &[Port]) -> anyhow::Result<()> {
            use tokio::io::AsyncWriteExt;
            let mut child = Command::new("nft")
                .args(["-f", "-"])
                .stdin(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()?;
            let mut stdin = child.stdin.take().expect("piped");
            stdin.write_all(self.ruleset(ports).as_bytes()).await?;
            drop(stdin);
            let out = child.wait_with_output().await?;
            anyhow::ensure!(
                out.status.success(),
                "nft: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
            Ok(())
        }

        /// The firewall is loaded.
        pub async fn present(&self) -> bool {
            Command::new("nft")
                .args(["list", "table", "inet", super::TABLE])
                .output()
                .await
                .is_ok_and(|o| o.status.success())
        }
    }

    /// No IPv6 link-local address on `link` (machines are IPv4 only). One
    /// would be a new address on the host each time a machine starts or
    /// moves, which every iroh endpoint on the host takes for a major
    /// network change and rebinds its UDP socket for.
    async fn no_link_local(link: &str) -> anyhow::Result<()> {
        let set = Command::new("ip")
            .args(["link", "set", "dev", link, "addrgenmode", "none"])
            .output()
            .await?;
        // Without IPv6 there's no address to keep off.
        if !set.status.success() {
            tracing::debug!(link, error = %String::from_utf8_lossy(&set.stderr).trim(), "addrgenmode none");
        }
        Ok(())
    }

    async fn link_exists(name: &str) -> bool {
        Command::new("ip")
            .args(["link", "show", "dev", name])
            .output()
            .await
            .is_ok_and(|o| o.status.success())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn network() -> Network {
        Network {
            bridge: "anbr0".into(),
            cidr: "10.213.0.0/16".parse().unwrap(),
            dns: vec![Ipv4Addr::new(1, 1, 1, 1), Ipv4Addr::new(9, 9, 9, 9)],
            deny: DEFAULT_DENY.iter().map(|s| s.to_string()).collect(),
            tap_user: None,
        }
    }

    #[test]
    fn addresses() {
        let c: Cidr = "10.213.7.9/16".parse().unwrap();
        assert_eq!(c.to_string(), "10.213.0.0/16");
        assert_eq!(c.mask(), Ipv4Addr::new(255, 255, 0, 0));
        assert_eq!(c.nth(1), Some(Ipv4Addr::new(10, 213, 0, 1)));
        assert_eq!(c.nth(65534), Some(Ipv4Addr::new(10, 213, 255, 254)));
        assert_eq!(c.nth(65535), None, "broadcast");
        assert_eq!(c.slots(), 65533);
        assert!("10.0.0.0/31".parse::<Cidr>().is_err());
        assert!("10.0.0.0".parse::<Cidr>().is_err());

        let n = network();
        let id = Uuid::parse_str("01234567-89ab-cdef-0123-456789abcdef").unwrap();
        let port = n.port(1, id, None).unwrap();
        assert_eq!(
            port,
            Port {
                tap: "antap6789abcdef".into(),
                mac: "02:67:89:ab:cd:ef".into(),
                ip: Ipv4Addr::new(10, 213, 0, 2),
            }
        );
        assert_eq!(port.tap.len(), 15, "IFNAMSIZ");
        assert_eq!(n.port(1, id, Some("antap1")).unwrap().tap, "antap1");
        assert_eq!(
            n.cmdline(&port, "box"),
            "ip=10.213.0.2::10.213.0.1:255.255.0.0:box:eth0:off:1.1.1.1:9.9.9.9 \
             anastro.hostname=box anastro.dns=1.1.1.1,9.9.9.9"
        );
    }

    #[test]
    fn ruleset_isolates_machines() {
        let n = network();
        let port = n.port(1, Uuid::nil(), Some("antap1")).unwrap();
        let rules = n.ruleset(std::slice::from_ref(&port));
        for line in [
            "table inet anastro-machines {",
            "iifname \"anbr0\" ct state established,related accept\n    iifname \"anbr0\" drop",
            "oifname \"anbr0\" drop",
            "iifname \"anbr0\" ip daddr { 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16, 100.64.0.0/10, 169.254.0.0/16 } drop",
            "ip saddr 10.213.0.0/16 ip saddr != 10.213.0.1 oifname != \"anbr0\" masquerade",
            "type filter hook forward priority 0; policy drop;",
            "iifname \"antap1\" ether saddr 02:00:00:00:00:00 ip saddr 10.213.0.2 accept",
            "iifname \"antap1\" ether saddr 02:00:00:00:00:00 arp saddr ether 02:00:00:00:00:00 arp saddr ip 10.213.0.2 accept",
            "iifname \"antap*\" drop",
        ] {
            assert!(rules.contains(line), "missing {line:?} in\n{rules}");
        }
    }
}
