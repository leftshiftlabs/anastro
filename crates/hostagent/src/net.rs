//! The machines' network (§2.3, §9.6): one bridge per host with the host's
//! address on it, a tap per machine on an isolated bridge port, an address per
//! machine from the host's range, and NAT out of the host's uplink.
//!
//! A machine reaches the internet and nothing else: not another machine
//! (isolated ports, and no forwarding back onto the bridge), not the host
//! (only replies to what the host started), not private ranges (the cluster's
//! network included), not any network the host has a route to other than its
//! default route (the LAN it's plugged into, whatever its addresses, and any
//! VPN or static route), and only from its own MAC and address. Inbound
//! traffic reaches machines through `apid` and the host agent, not over IP.
//! The rules are one nftables table per family, replaced as a whole; the host
//! agent loads them again when the host's routes change.
//!
//! With the egress proxy on (`anastrod egress`, `docs/package-firewall.md`),
//! every new TCP connection a machine opens to port 80 or 443 on the
//! internet goes to it, on the host's address on the bridge, and it passes
//! the connection on (or checks it, for the package registries). QUIC's
//! handshake packets (UDP 443, long-header) go to its netfilter queue, which
//! reads their hostname and drops the registries', so those fall back to TCP.

use std::net::Ipv4Addr;
use std::str::FromStr;

use anyhow::{Context, bail};
use uuid::Uuid;

const TABLE: &str = "anastro-machines";

/// Never reachable from a machine, whatever the host's routes say: private,
/// shared (CGNAT), link-local and special-purpose ranges, multicast and the
/// reserved block (with the broadcast address).
pub const DEFAULT_DENY: &[&str] = &[
    "0.0.0.0/8",
    "10.0.0.0/8",
    "100.64.0.0/10",
    "169.254.0.0/16",
    "172.16.0.0/12",
    "192.0.0.0/24",
    "192.168.0.0/16",
    "198.18.0.0/15",
    "224.0.0.0/4",
    "240.0.0.0/4",
];

/// An IPv4 network as `a.b.c.d/n`, or a bare address as `/32`.
fn net(s: &str) -> Option<(u32, u8)> {
    let (addr, prefix) = s.split_once('/').unwrap_or((s, "32"));
    let addr: Ipv4Addr = addr.parse().ok()?;
    let prefix: u8 = prefix.parse().ok().filter(|p| *p <= 32)?;
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    Some((u32::from(addr) & mask, prefix))
}

fn covers((a, p): (u32, u8), (b, q): (u32, u8)) -> bool {
    let mask = if p == 0 { 0 } else { u32::MAX << (32 - p) };
    p <= q && (b & mask) == a
}

/// `nets` without those another one covers, so an nftables set takes them
/// (it refuses overlapping intervals). What isn't an IPv4 network is dropped.
pub fn merged(nets: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut all: Vec<(u32, u8)> = nets.into_iter().filter_map(|n| net(&n)).collect();
    all.sort_by_key(|&(a, p)| (p, a));
    all.dedup();
    let mut out: Vec<(u32, u8)> = Vec::new();
    for n in all {
        if !out.iter().any(|&o| covers(o, n)) {
            out.push(n);
        }
    }
    out.sort();
    out.into_iter()
        .map(|(a, p)| format!("{}/{p}", Ipv4Addr::from(a)))
        .collect()
}

/// The networks the host routes to other than by its default route, from
/// `ip -j -4 route show table all`: what's on its LAN, a VPN's or a static
/// route's, in any table (policy routing too). Not the machines' bridge or
/// taps, nor local, broadcast or multicast routes, nor any wider than a /8.
pub fn routed(json: &str, bridge: &str) -> Vec<String> {
    let Ok(serde_json::Value::Array(routes)) = serde_json::from_str(json) else {
        return Vec::new();
    };
    routes
        .iter()
        .filter(|r| r["type"].as_str().is_none_or(|t| t == "unicast"))
        .filter(|r| {
            let dev = r["dev"].as_str().unwrap_or("");
            dev != bridge && dev != "lo" && !dev.starts_with("antap")
        })
        .filter_map(|r| r["dst"].as_str())
        // Wider than a /8 is no LAN: a VPN that takes all traffic routes 0/1
        // and 128/1, the internet, in place of a default route.
        .filter(|d| *d != "default" && net(d).is_some_and(|(_, p)| p >= 8))
        .map(str::to_owned)
        .collect()
}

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
    /// The egress proxy machines' web connections go through.
    pub egress: Option<Egress>,
}

#[derive(Debug, Clone)]
pub struct Egress {
    /// Where it listens, on the host's address on the bridge.
    pub port: u16,
    /// What the host agent tells it of the machines
    /// ([`anastro_egress::Machines`]).
    pub machines: std::path::PathBuf,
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

    /// Both tables, for `nft -f`; `routed` is the networks the host routes to
    /// besides by default ([`routed`]), denied as the fixed ones are.
    pub fn ruleset(&self, ports: &[Port], routed: &[String]) -> String {
        let br = &self.bridge;
        let cidr = self.cidr;
        let deny = merged(self.deny.iter().chain(routed).cloned());
        let mut s =
            format!("table inet {TABLE}\ndelete table inet {TABLE}\ntable inet {TABLE} {{\n");
        // The proxy: only what the rule below sent it, not a machine dialing
        // the host's address itself. The node's own firewall drops what it
        // wasn't told about, and accepts this mark (`PRIVATE_MARK` in
        // anastro-api, `extraInputRules` in nix/modules/anastro.nix).
        let proxy = self
            .egress
            .as_ref()
            .map(|e| {
                format!(
                    "    iifname \"{br}\" tcp dport {} ct status dnat meta mark set 0x414e accept\n",
                    e.port
                )
            })
            .unwrap_or_default();
        s += &format!(
            "  chain input {{\n    type filter hook input priority -5; policy accept;\n    iifname \"{br}\" ct state established,related accept\n{proxy}    iifname \"{br}\" drop\n  }}\n"
        );
        s += &format!(
            "  chain forward {{\n    type filter hook forward priority -5; policy accept;\n    oifname \"{br}\" ct state established,related accept\n    oifname \"{br}\" drop\n"
        );
        if !deny.is_empty() {
            s += &format!(
                "    iifname \"{br}\" ip daddr {{ {} }} drop\n",
                deny.join(", ")
            );
        }
        s += &format!(
            "    iifname \"{br}\" ip saddr != {cidr} drop\n    iifname \"{br}\" meta nfproto ipv6 drop\n"
        );
        // QUIC's handshake (long-header packets) to the proxy, which reads
        // where it's for; the connection's data after it stays here.
        if self.egress.is_some() {
            s += &format!(
                "    iifname \"{br}\" udp dport 443 @th,64,8 & 0xc0 == 0xc0 queue num {}\n",
                anastro_egress::QUIC_QUEUE
            );
        }
        s += "  }\n";
        // To the proxy: web connections to the internet, not to the host
        // (which input drops) nor where machines may never go (which forward
        // drops).
        if let Some(e) = &self.egress {
            s += &format!(
                "  chain prerouting {{\n    type nat hook prerouting priority dstnat; policy accept;\n    iifname \"{br}\" fib daddr type local return\n"
            );
            if !deny.is_empty() {
                s += &format!(
                    "    iifname \"{br}\" ip daddr {{ {} }} return\n",
                    deny.join(", ")
                );
            }
            s += &format!(
                "    iifname \"{br}\" ip saddr {cidr} tcp dport {{ 80, 443 }} redirect to :{}\n  }}\n",
                e.port
            );
        }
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

        /// The networks the host routes to besides by default ([`super::routed`]).
        pub async fn routes(&self) -> anyhow::Result<Vec<String>> {
            let out = Command::new("ip")
                .args(["-j", "-4", "route", "show", "table", "all"])
                .output()
                .await?;
            anyhow::ensure!(
                out.status.success(),
                "ip route: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
            let mut routes = super::routed(&String::from_utf8_lossy(&out.stdout), &self.bridge);
            routes.sort();
            routes.dedup();
            Ok(routes)
        }

        pub async fn apply(&self, ports: &[Port], routed: &[String]) -> anyhow::Result<()> {
            use tokio::io::AsyncWriteExt;
            let mut child = Command::new("nft")
                .args(["-f", "-"])
                .stdin(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()?;
            let mut stdin = child.stdin.take().expect("piped");
            stdin
                .write_all(self.ruleset(ports, routed).as_bytes())
                .await?;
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
            egress: None,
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
        // The host's LAN on public addresses, and a VPN's network inside a denied range.
        let routed = ["203.0.113.0/24".to_owned(), "10.8.0.0/24".to_owned()];
        let rules = n.ruleset(std::slice::from_ref(&port), &routed);
        for line in [
            "table inet anastro-machines {",
            "iifname \"anbr0\" ct state established,related accept\n    iifname \"anbr0\" drop",
            "oifname \"anbr0\" drop",
            "iifname \"anbr0\" ip daddr { 0.0.0.0/8, 10.0.0.0/8, 100.64.0.0/10, 169.254.0.0/16, 172.16.0.0/12, \
             192.0.0.0/24, 192.168.0.0/16, 198.18.0.0/15, 203.0.113.0/24, 224.0.0.0/4, 240.0.0.0/4 } drop",
            "ip saddr 10.213.0.0/16 ip saddr != 10.213.0.1 oifname != \"anbr0\" masquerade",
            "type filter hook forward priority 0; policy drop;",
            "iifname \"antap1\" ether saddr 02:00:00:00:00:00 ip saddr 10.213.0.2 accept",
            "iifname \"antap1\" ether saddr 02:00:00:00:00:00 arp saddr ether 02:00:00:00:00:00 arp saddr ip 10.213.0.2 accept",
            "iifname \"antap*\" drop",
        ] {
            assert!(rules.contains(line), "missing {line:?} in\n{rules}");
        }
    }

    #[test]
    fn web_connections_go_through_the_proxy() {
        let mut n = network();
        let port = n.port(1, Uuid::nil(), Some("antap1")).unwrap();
        let off = n.ruleset(std::slice::from_ref(&port), &[]);
        assert!(!off.contains("prerouting") && !off.contains("queue"));
        n.egress = Some(Egress {
            port: 7449,
            machines: "/x".into(),
        });
        let rules = n.ruleset(std::slice::from_ref(&port), &["203.0.113.0/24".to_owned()]);
        for line in [
            "iifname \"anbr0\" ct state established,related accept\n    iifname \"anbr0\" tcp dport 7449 ct status dnat meta mark set 0x414e accept\n    iifname \"anbr0\" drop",
            "iifname \"anbr0\" meta nfproto ipv6 drop\n    iifname \"anbr0\" udp dport 443 @th,64,8 & 0xc0 == 0xc0 queue num 7449\n  }",
            "type nat hook prerouting priority dstnat; policy accept;\n    iifname \"anbr0\" fib daddr type local return",
            "iifname \"anbr0\" ip daddr { 0.0.0.0/8, 10.0.0.0/8, 100.64.0.0/10, 169.254.0.0/16, 172.16.0.0/12, \
             192.0.0.0/24, 192.168.0.0/16, 198.18.0.0/15, 203.0.113.0/24, 224.0.0.0/4, 240.0.0.0/4 } return",
            "iifname \"anbr0\" ip saddr 10.213.0.0/16 tcp dport { 80, 443 } redirect to :7449",
        ] {
            assert!(rules.contains(line), "missing {line:?} in\n{rules}");
        }
    }

    #[test]
    fn overlapping_networks_merge_into_the_wider() {
        let nets = [
            "10.0.0.0/8",
            "10.1.2.0/24",
            "192.168.1.7",
            "192.168.1.0/24",
            "1.2.3.4/32",
            "bogus",
        ];
        assert_eq!(
            merged(nets.map(str::to_owned)),
            ["1.2.3.4/32", "10.0.0.0/8", "192.168.1.0/24"]
        );
    }

    #[test]
    fn the_hosts_routes_but_the_default_and_its_own_bridge() {
        let json = r#"[
            {"dst":"default","gateway":"203.0.113.1","dev":"eth0"},
            {"dst":"203.0.113.0/24","dev":"eth0","protocol":"kernel","scope":"link","prefsrc":"203.0.113.9"},
            {"dst":"10.213.0.0/16","dev":"anbr0","protocol":"kernel","scope":"link"},
            {"dst":"198.51.100.0/24","dev":"wg0","table":"52"},
            {"dst":"0.0.0.0/1","dev":"tun0"},
            {"dst":"128.0.0.0/1","dev":"tun0"},
            {"type":"local","dst":"203.0.113.9","dev":"eth0","table":"local"},
            {"type":"broadcast","dst":"203.0.113.255","dev":"eth0","table":"local"},
            {"dst":"127.0.0.0/8","dev":"lo","table":"local","type":"local"}
        ]"#;
        assert_eq!(routed(json, "anbr0"), ["203.0.113.0/24", "198.51.100.0/24"]);
        assert!(routed("not json", "anbr0").is_empty());
    }
}
