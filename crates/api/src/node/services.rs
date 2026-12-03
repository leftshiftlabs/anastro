//! What a node runs, derived from its config at runtime (§2.1, §3).
//!
//! The image is the same on every node of every cluster: Postgres or Patroni,
//! etcd, `apid` and the relay are installed but dormant. `machined` renders
//! their settings from the config it holds and starts the ones this node needs.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::os::unix::fs::{PermissionsExt, chown};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anastro_config::{AccessMode, Config, PiDatabase, Role, SyncMode};
use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::process::Command;

pub const APID: &str = "anastro-apid.service";
/// Scheduler and reconcilers; every control-plane node runs one, the one
/// holding the lock leads (§2.1).
pub const SCHEDD: &str = "anastro-schedd.service";
/// The Pi Durable sidecar (§14.9).
pub const AGENTS: &str = "anastro-agents.service";
/// Where the sidecar listens; only apid on this node calls it.
pub const AGENTS_LISTEN: &str = "127.0.0.1:7445";
/// apid's socket for the sidecar (thread tokens, §17.4), in a directory only
/// apid and the sidecar's group can enter.
pub const AGENTS_API_SOCKET: &str = "/run/anastro-agents-api/apid.sock";
pub const RELAY: &str = "anastro-relay.service";
/// The tunnel's connector (§11.5), as its own user, which the firewall
/// keys its egress rules on.
pub const CLOUDFLARED: &str = "anastro-cloudflared.service";
pub const CLOUDFLARED_USER: &str = "anastro-cloudflared";
/// Under `run_dir`: the connector's config, with the ingress `machined` renders.
pub const CLOUDFLARED_CONFIG: &str = "cloudflared.yml";
/// `apid`'s hooks listener: all the tunnel's hooks hostname reaches (§11.5).
pub const HOOKS_LISTEN: &str = "127.0.0.1:7446";
/// `cloudflared`'s metrics and `/ready`, on loopback, for the `TunnelDown`
/// alert (§11.5).
pub const CLOUDFLARED_METRICS: &str = "127.0.0.1:7447";
/// Under `run_dir`: the public half of the operator bundle's recovery key
/// (§18.3), which `machined` and the relay admit beside the enrolled set.
pub const RECOVERY_KEY: &str = "recovery-key";

/// Under `run_dir`: the endpoints of the nodes the signed config names, which
/// `machined` keeps for the relay (§11.4).
pub const RELAY_NODES: &str = "relay-nodes";
pub const KEYD: &str = "anastro-keyd.service";
/// The cluster secret store (§8.2), and the socket only its group (apid's
/// user is in it) and root reach.
pub const SECRETD: &str = "anastro-secretd.service";
pub const SECRETD_SOCKET: &str = "/run/anastro-secretd/secretd.sock";
/// The 1Password resolver (§19.4), and the socket only apid's group reaches.
pub const OPD: &str = "anastro-opd.service";
/// 1Password's SDK for opd: socket-activated, so machined starts the socket.
pub const OP_SDK: &str = "anastro-op-sdk.socket";
pub const OPD_SOCKET: &str = "/run/anastro-opd/opd.sock";
pub const PATRONI: &str = "patroni.service";
/// Under `run_dir`: Postgres's TLS certificate and key in HA mode.
const PG_TLS_CERT: &str = "postgres-tls/server.pem";
const PG_TLS_KEY: &str = "postgres-tls/server.key";
/// Postgres 18 offers only `X25519:prime256v1` by default: lead with the
/// post-quantum hybrid, which OpenSSL 3.5 has.
const PG_TLS_GROUPS: &str = "X25519MLKEM768:X25519:prime256v1";
/// The Patroni cluster of the other major, while a major upgrade runs (§6.5).
pub const PATRONI_OTHER: &str = "patroni-other.service";
pub const POSTGRESQL: &str = "postgresql.service";
pub const ETCD: &str = "etcd.service";
pub const HOSTAGENT: &str = "anastro-hostagent.service";
/// The DWFS runner beside the host agent, on a worker with the filesystem on
/// (§13.2).
pub const DWFSD: &str = "anastro-dwfsd.service";
/// The machines' egress proxy and package firewall, beside the host agent
/// on a Linux worker (`docs/package-firewall.md`).
pub const EGRESS: &str = "anastro-egress.service";
/// Garage, and its gateway, on a storage node (§12.5).
pub const GARAGE: &str = "anastro-garage.service";
pub const OBJECTS: &str = "anastro-objects.service";
/// Under `run_dir`: the endpoints the gateway admits, the nodes the signed
/// config names, which `machined` keeps (§12.5).
pub const OBJECTS_NODES: &str = "objects-nodes";
/// The signed endpoint IDs, names and private addresses of storage nodes.
pub const STORAGE_NODES: &str = "storage-nodes";
/// The gateway's socket, which `machined` hands `anastro/objects/1` streams
/// and its own forwarder's to.
pub const OBJECTS_SOCKET: &str = "/run/anastro-objects/gateway.sock";
/// Where `machined` hands authenticated Garage reconciliation streams to the
/// storage gateway.
pub const GARAGE_ADMIN_SOCKET: &str = "/run/anastro-objects/admin.sock";
/// Where the storage gateway asks `machined` to dial storage peers with this
/// node's iroh identity.
pub const GARAGE_ADMIN_DIAL_SOCKET: &str = "/run/anastro/garage-admin-dial.sock";
pub const OBJECTS_READINESS: &str = "/run/anastro-objects/readiness.json";
/// Garage's metadata and data, on `node.storage.objects_disk` if set.
pub const GARAGE_DIR: &str = "/var/lib/anastro-garage";
/// Garage's RPC port between storage nodes. Its admin API is loopback-only.
const GARAGE_PORTS: &str = "3901";
/// Where machines run, capped by `node.worker.max_cpu`/`max_memory` (§2.3).
pub const WORKLOADS: &str = "workloads.slice";
/// Without `node.worker.vm_disk`, what machines may take of the node's own
/// disk (§2.3).
const VM_DIR_CAP: &str = "50%";

/// Where things are in the image. Fixed per image, not per cluster.
#[derive(Debug, Clone)]
pub struct Layout {
    /// Rendered settings go here (`/run/anastro`).
    pub run_dir: PathBuf,
    /// Random credential shared by apid and the agents sidecar for this
    /// machined boot. It stays stable while service plans are recalculated.
    pub agents_token: String,
    /// Secrets as files: `secret:a/b` is `a/b` (§8).
    pub secrets_dir: PathBuf,
    /// The image's own Postgres binaries, for Patroni.
    pub postgres_bin: PathBuf,
    /// Every Postgres major the image ships, and its binaries (§6.5).
    pub postgres_majors: BTreeMap<u32, PathBuf>,
    /// The image's Postgres settings (`postgresql.conf`), for a major the
    /// stock unit wasn't built for.
    pub postgres_conf: PathBuf,
    /// Which major the node runs, and any major upgrade under way (on /var).
    pub postgres_state: PathBuf,
    /// Creates `apid`'s role and database once Patroni has bootstrapped.
    pub post_bootstrap: PathBuf,
    /// Postgres's archive command runs it: `<walg> wal-push %p`.
    pub walg: PathBuf,
    /// systemd-sysupdate, for upgrades (§9.3).
    pub sysupdate: PathBuf,
    /// Where a release is downloaded and checked before it's written, on
    /// /var (`/var/lib/anastro-node/release`).
    pub downloads: PathBuf,
    /// Highest release that completed the boot health and blessing path.
    pub release_floor: PathBuf,
    /// While it exists, on /var, the node is held for a restore of the
    /// Patroni cluster: Patroni and `apid` stay stopped, reboots included.
    pub restore_hold: PathBuf,
    /// systemd drop-ins (`/run/systemd/system`).
    pub unit_dir: PathBuf,
    /// systemd-networkd runtime files (`/run/systemd/network`).
    pub network_dir: PathBuf,
    /// `apid`'s control socket: a cutover pauses its writes through it (§6.2).
    pub apid_control: PathBuf,
    /// `/proc/meminfo`: what a worker node's machines may use is checked
    /// against it (§2.3).
    pub meminfo: PathBuf,
    /// The image has `anastro-dwfsd.service`.
    pub dwfsd: bool,
    /// The image has `anastro-egress.service`.
    pub egress: bool,
    /// Patroni requires the watchdog (§6.1). Off only where nodes share a
    /// kernel, and so its one watchdog (the KVM dev cluster's containers).
    pub patroni_watchdog: bool,
}

/// Postgres's data directory under Patroni.
pub const PATRONI_PGDATA: &str = "/var/lib/patroni/pgdata";
/// Under Patroni, a database a major upgrade made has a data directory and a
/// scope of its own, named for its WAL-G prefix (`pg18-<started>`, §6.5).
pub fn patroni_pgdata(prefix: Option<&str>) -> PathBuf {
    match prefix {
        None => PATRONI_PGDATA.into(),
        Some(p) => Path::new("/var/lib/patroni").join(p),
    }
}
pub fn scope(cfg: &Config, prefix: Option<&str>) -> String {
    match prefix {
        None => cfg.cluster.name.clone(),
        Some(p) => format!("{}-{p}", cfg.cluster.name),
    }
}
/// Postgres's data directories in single mode: one per major, as NixOS lays
/// them out.
pub fn single_pgdata(major: u32) -> PathBuf {
    PathBuf::from(format!("/var/lib/postgresql/{major}"))
}

/// Ports reachable from `network.private.cidr` only (§11.1).
/// 5433 and 8009 are the other major's Postgres and Patroni during a major
/// upgrade.
const PRIVATE_PORTS: &str = "5432, 5433, 8008, 8009, 2379, 2380, 2381, 3340";
/// Packets `machined`'s table marks for the image's firewall to accept.
pub const PRIVATE_MARK: &str = "0x414e";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    pub path: PathBuf,
    pub content: String,
    pub mode: u32,
    /// Group that may read it; root owns every rendered file.
    pub group: Option<&'static str>,
    /// Restarted when the file changes under it.
    pub unit: Option<&'static str>,
}

/// Secrets a unit gets as systemd credentials (§8.6). As the unit starts,
/// systemd (as root) copies each from the node's tmpfs, which only root
/// reads, into the unit's own credentials directory (`$CREDENTIALS_DIRECTORY`,
/// `%d`), so no copy is rendered under `run_dir` for other services to
/// read. The drop-in names a digest of the values, so changing one restarts
/// the unit; it's root's alone, as the digest is of secrets.
struct Credentials {
    unit: &'static str,
    conf: String,
    digest: sha2::Sha256,
}

impl Credentials {
    fn new(unit: &'static str) -> Self {
        Self {
            unit,
            conf: String::new(),
            digest: sha2::Digest::new(),
        }
    }

    /// Secret `path` as credential `id`; with `var`, an environment
    /// variable naming its file.
    fn add(
        &mut self,
        layout: &Layout,
        id: &str,
        path: &str,
        var: Option<&str>,
    ) -> anyhow::Result<()> {
        use sha2::Digest;
        let file = layout.secrets_dir.join(path);
        let value = std::fs::read(&file).with_context(|| format!("reading {}", file.display()))?;
        for part in [id.as_bytes(), b"\0", &value, b"\0"] {
            self.digest.update(part);
        }
        self.conf
            .push_str(&format!("LoadCredential={id}:{}\n", file.display()));
        if let Some(var) = var {
            self.env(var, &format!("%d/{id}"));
        }
        Ok(())
    }

    fn env(&mut self, var: &str, value: &str) {
        self.conf
            .push_str(&format!("Environment=\"{var}={value}\"\n"));
    }

    /// Any other `[Service]` line.
    fn line(&mut self, line: &str) {
        self.conf.push_str(line);
        self.conf.push('\n');
    }

    /// The unit's drop-in `name`.
    fn file(self, layout: &Layout, name: &str) -> File {
        use sha2::Digest;
        let digest = self.digest.finalize();
        File {
            path: layout.unit_dir.join(format!("{}.d/{name}", self.unit)),
            content: format!(
                "{CREDENTIALS_HEADER}{}\n[Service]\n{}",
                data_encoding::HEXLOWER.encode(&digest[..16]),
                self.conf
            ),
            mode: 0o600,
            group: None,
            unit: Some(self.unit),
        }
    }
}

/// A unit's credentials drop-in, beside the drop-ins `machined` renders
/// for other reasons.
const CREDENTIALS_CONF: &str = "50-anastro-credentials.conf";
/// How a drop-in with credentials starts.
const CREDENTIALS_HEADER: &str = "# Rendered by machined. Credentials digest: ";

/// The workspaces store for `apid` (credentials and presigned PUTs for
/// runners, uploads checked) or `schedd` (GC, §13.12): `dwfs.json`, and the
/// store's root credentials as that unit's credentials (§12.3), named for
/// their paths with `.` for `/`, as `anastro_objstore` reads them.
fn dwfs_store(
    cfg: &Config,
    layout: &Layout,
    dir: &Path,
    unit: &'static str,
    files: &mut Vec<File>,
    env: &mut Vec<(&'static str, String)>,
    creds: &mut Credentials,
) -> anyhow::Result<()> {
    let Some(dwfs) = dwfs_control::config::DwfsConfig::from_config(cfg) else {
        return Ok(());
    };
    for secret in dwfs.secrets() {
        creds.add(
            layout,
            &secret.path().replace('/', "."),
            secret.path(),
            None,
        )?;
    }
    files.push(File {
        path: dir.join("dwfs.json"),
        content: serde_json::to_string_pretty(&dwfs)?,
        mode: 0o640,
        group: Some("anastro"),
        unit: Some(unit),
    });
    env.push((
        "ANASTRO_DWFS_CONFIG",
        dir.join("dwfs.json").display().to_string(),
    ));
    creds.env("ANASTRO_DWFS_SECRETS", "%d");
    Ok(())
}

/// Everything a node runs, from its config.
#[derive(Debug, Clone)]
pub struct Plan {
    pub node: String,
    pub ha: bool,
    /// This node's private address (`node.network.interfaces[0]`).
    pub ip: Option<IpAddr>,
    /// The node API's names for the units it runs, in start order.
    pub services: Vec<(String, String)>,
    pub files: Vec<File>,
    /// nftables script for `machined`'s own table.
    pub firewall: Option<String>,
    /// `node.boot.secure_boot`: the node isn't healthy booted without it.
    pub secure_boot: bool,
    /// In HA, every control-plane node's name and private address, this one's
    /// included.
    pub peers: Vec<(String, String)>,
    /// The Postgres major it runs, its binaries and data directory.
    pub major: u32,
    pub pg_bin: PathBuf,
    pub pgdata: PathBuf,
    /// Where it archives under the cluster's WAL-G prefix, after a major
    /// upgrade (§6.5).
    pub walg_prefix: Option<String>,
}

impl Plan {
    pub fn patroni_url(&self) -> Option<String> {
        self.ip
            .filter(|_| self.ha)
            .map(|ip| format!("http://{ip}:8008"))
    }

    pub fn pg_user(&self) -> &'static str {
        if self.ha { "patroni" } else { "postgres" }
    }

    pub fn pg_socket(&self) -> &'static str {
        if self.ha {
            "/run/patroni"
        } else {
            "/run/postgresql"
        }
    }
}

impl Layout {
    /// The major the image's own unit runs.
    pub fn default_major(&self) -> u32 {
        self.postgres_majors
            .iter()
            .find(|(_, bin)| **bin == self.postgres_bin)
            .map_or(0, |(m, _)| *m)
    }
}

pub fn ha(cfg: &Config) -> bool {
    anastro_config::postgres_ha(cfg)
}

/// The node runs the control plane; a worker-only node runs none of it (§2.3).
pub fn controlplane(cfg: &Config) -> bool {
    cfg.node
        .as_ref()
        .is_some_and(|n| n.roles.contains(&Role::Controlplane))
}

pub fn plan(cfg: &Config, layout: &Layout) -> anyhow::Result<Plan> {
    let node = cfg.node.as_ref().context("the config has no [node]")?;
    let ip = node
        .network
        .interfaces
        .first()
        .and_then(|i| i.addresses.first())
        .map(|a| a.split('/').next().unwrap_or(a).parse::<IpAddr>())
        .transpose()
        .context("node.network.interfaces[0].addresses[0]")?;
    let cidr = cfg.network.private.as_ref().map(|p| p.cidr.as_str());
    if !node.roles.contains(&Role::Controlplane) {
        return worker_only(cfg, node, ip, layout);
    }
    let ha = ha(cfg);
    let run = |name: &str| layout.run_dir.join(name);
    let secret = |name: &str| -> anyhow::Result<String> {
        let path = layout.secrets_dir.join(name);
        std::fs::read_to_string(&path)
            .map(|s| s.trim_end().to_owned())
            .with_context(|| format!("reading {}", path.display()))
    };

    let mut files = Vec::new();
    let mut services = Vec::new();
    let mut apid_env = vec![
        ("ANASTRO_NODE_NAME", node.name.clone()),
        ("ANASTRO_CLUSTER_ID", cfg.cluster.id.clone()),
        (
            "ANASTRO_READINESS_FILE",
            layout.run_dir.join("readiness.json").display().to_string(),
        ),
    ];
    let mut apid_creds = Credentials::new(APID);
    let major = super::pg_upgrade::active(layout);
    let prefix = super::pg_upgrade::prefix(layout);
    let bin = |major: u32| {
        layout
            .postgres_majors
            .get(&major)
            .cloned()
            .unwrap_or_else(|| layout.postgres_bin.clone())
    };
    let pg_bin = bin(major);
    let other = super::pg_upgrade::ha::other(layout).filter(|_| ha);
    let mut cluster = Vec::new();

    if ha {
        let ip = ip.context("HA mode needs node.network.interfaces[0].addresses")?;
        let members = &cfg
            .network
            .private
            .as_ref()
            .context("HA mode needs network.private")?
            .members;
        let addr = |n: &String| {
            members
                .get(n)
                .with_context(|| format!("network.private.members has no {n}"))
        };
        let peers = cfg
            .cluster
            .control_plane
            .iter()
            .map(|n| Ok((n.clone(), addr(n)?.clone())))
            .collect::<anyhow::Result<Vec<_>>>()?;
        let cidr = cidr.context("HA mode needs network.private.cidr")?;
        cluster.clone_from(&peers);

        files.push(File {
            path: run("etcd.env"),
            content: env_file(&[
                ("ETCD_NAME", node.name.clone()),
                ("ETCD_DATA_DIR", "/var/lib/etcd".into()),
                (
                    "ETCD_LISTEN_CLIENT_URLS",
                    format!("http://{ip}:2379,http://127.0.0.1:2379"),
                ),
                ("ETCD_ADVERTISE_CLIENT_URLS", format!("http://{ip}:2379")),
                (
                    "ETCD_LISTEN_PEER_URLS",
                    if super::etcd::legacy_peers() {
                        format!("http://{ip}:2380,https://{ip}:2381")
                    } else {
                        format!("https://{ip}:2381")
                    },
                ),
                (
                    "ETCD_INITIAL_ADVERTISE_PEER_URLS",
                    format!("https://{ip}:2381"),
                ),
                (
                    "ETCD_INITIAL_CLUSTER",
                    peers
                        .iter()
                        .map(|(n, a)| format!("{n}=https://{a}:2381"))
                        .collect::<Vec<_>>()
                        .join(","),
                ),
                ("ETCD_INITIAL_CLUSTER_STATE", "new".into()),
                ("ETCD_INITIAL_CLUSTER_TOKEN", cfg.cluster.id.clone()),
                ("ETCD_PEER_CLIENT_CERT_AUTH", "true".into()),
                (
                    "ETCD_PEER_TRUSTED_CA_FILE",
                    run("etcd-tls/ca.pem").display().to_string(),
                ),
                (
                    "ETCD_PEER_CERT_FILE",
                    run("etcd-tls/peer.pem").display().to_string(),
                ),
                (
                    "ETCD_PEER_KEY_FILE",
                    run("etcd-tls/peer.key").display().to_string(),
                ),
            ]),
            mode: 0o644,
            group: None,
            unit: Some(ETCD),
        });
        for (name, path) in [
            ("ca.pem", "etcd/trusted_ca"),
            ("peer.pem", "etcd/peer_certificate"),
            ("peer.key", "etcd/peer_key"),
        ] {
            files.push(File {
                path: run(&format!("etcd-tls/{name}")),
                content: secret(path)?,
                mode: 0o640,
                group: Some("etcd"),
                unit: Some(ETCD),
            });
        }
        // Postgres serves TLS with the node's etcd peer identity: a key and a
        // certificate for its private IP. Clients don't verify it (they connect
        // with `sslmode=require`), so no restart when it's renewed; Postgres
        // reads the new one at its next reload.
        for (name, path, mode, group) in [
            (PG_TLS_CERT, "etcd/peer_certificate", 0o644, None),
            (PG_TLS_KEY, "etcd/peer_key", 0o640, Some("patroni")),
        ] {
            files.push(File {
                path: run(name),
                content: secret(path)?,
                mode,
                group,
                unit: None,
            });
        }
        let instance = |prefix: Option<&str>, bin_dir: PathBuf, other: bool| Instance {
            scope: scope(cfg, prefix),
            data_dir: patroni_pgdata(prefix),
            bin_dir,
            other,
        };
        let active = instance(prefix.as_deref(), pg_bin.clone(), false);
        files.push(File {
            path: run("patroni/patroni.yml"),
            content: patroni(cfg, layout, &node.name, ip, &peers, cidr, &active),
            mode: 0o644,
            group: None,
            unit: Some(PATRONI),
        });
        // During a major upgrade, the other major's cluster beside it.
        if let Some((major, prefix)) = &other {
            let other = instance(prefix.as_deref(), bin(*major), true);
            files.push(File {
                path: run("patroni-other/patroni.yml"),
                content: patroni(cfg, layout, &node.name, ip, &peers, cidr, &other),
                mode: 0o644,
                group: None,
                unit: Some(PATRONI_OTHER),
            });
        }
        files.push(File {
            path: run("patroni/patroni.env"),
            content: env_file(&[
                ("PATRONI_SUPERUSER_PASSWORD", secret("postgres/superuser")?),
                (
                    "PATRONI_REPLICATION_PASSWORD",
                    secret("postgres/replication")?,
                ),
                ("PATRONI_REWIND_PASSWORD", secret("postgres/rewind")?),
                ("PATRONI_RESTAPI_USERNAME", "anastro".into()),
                ("PATRONI_RESTAPI_PASSWORD", secret("postgres/restapi")?),
                ("ANASTRO_DB_PASSWORD", secret("postgres/anastro")?),
            ]),
            mode: 0o640,
            group: Some("patroni"),
            unit: Some(PATRONI),
        });
        apid_creds.add(
            layout,
            "db-password",
            "postgres/anastro",
            Some("ANASTRO_DATABASE_PASSWORD_FILE"),
        )?;
        apid_env.push(("ANASTRO_DATABASE_URL", ha_dsn(&peers)));
        services.push(("etcd".into(), ETCD.into()));
        services.push(("postgres".into(), PATRONI.into()));
        if other.is_some() {
            services.push(("postgres-other".into(), PATRONI_OTHER.into()));
        }
    } else {
        let remote_storage = anastro_config::garage_store(cfg).is_some()
            && cfg.storage_nodes.keys().any(|name| name != &node.name);
        let listen = if remote_storage {
            format!(
                "\nlisten_addresses = '127.0.0.1,{}'",
                ip.context("a remote Garage gateway needs the control plane's private address")?
            )
        } else {
            String::new()
        };
        files.push(File {
            path: run("postgresql.conf"),
            content: format!(
                "max_connections = {}{listen}\n",
                cfg.postgres.max_connections
            ),
            mode: 0o644,
            group: None,
            unit: Some(POSTGRESQL),
        });
        apid_env.push((
            "ANASTRO_DATABASE_URL",
            "postgres:///anastro?host=/run/postgresql&user=anastro".into(),
        ));
        services.push(("postgres".into(), POSTGRESQL.into()));
        if remote_storage {
            let cidr = cidr.context("a remote Garage gateway needs network.private.cidr")?;
            files.push(File {
                path: run("postgresql-objects-hba.conf"),
                content: format!("host anastro anastro {cidr} scram-sha-256\n"),
                mode: 0o640,
                group: Some("postgres"),
                unit: Some(POSTGRESQL),
            });
            let mut postgres_creds = Credentials::new(POSTGRESQL);
            postgres_creds.add(layout, "objects-db-password", "postgres/anastro", None)?;
            files.push(postgres_creds.file(layout, CREDENTIALS_CONF));
        }
        // The stock unit runs the image's own major. Another one, after a
        // major upgrade (§6.5), runs from its own binaries and data
        // directory, with the image's settings; its pre-start (initdb of the
        // stock major) is dropped.
        let content = if major == layout.default_major() {
            "# The image's own Postgres major.\n".to_owned()
        } else {
            let dir = single_pgdata(major);
            format!(
                "[Unit]\nRequiresMountsFor={dir}\n[Service]\nEnvironment=PGDATA={dir}\nStateDirectory=postgresql/{major}\nExecStartPre=\nExecStart=\nExecStart={bin} -c config_file={conf}\n",
                dir = dir.display(),
                bin = pg_bin.join("postgres").display(),
                conf = layout.postgres_conf.display(),
            )
        };
        files.push(File {
            path: layout
                .unit_dir
                .join(format!("{POSTGRESQL}.d/60-anastro-major.conf")),
            content,
            mode: 0o644,
            group: None,
            unit: Some(POSTGRESQL),
        });
    }

    // The gateway's keys (§17), and its settings; apid restarts when they change.
    if cfg.inference.enabled {
        for (path, id, var) in [
            (
                "inference/kek",
                "inference-kek",
                "ANASTRO_INFERENCE_KEK_FILE",
            ),
            (
                "tokens/signing_key",
                "token-signing-key",
                "ANASTRO_TOKEN_KEY_FILE",
            ),
        ] {
            apid_creds.add(layout, id, path, Some(var))?;
        }
        if layout
            .secrets_dir
            .join(anastro_config::INFERENCE_PREVIOUS_KEK)
            .exists()
        {
            apid_creds.add(
                layout,
                "inference-previous-kek",
                anastro_config::INFERENCE_PREVIOUS_KEK,
                Some("ANASTRO_INFERENCE_PREVIOUS_KEK_FILE"),
            )?;
        }
        apid_env.push((
            "ANASTRO_INFERENCE_PERSONAL_MAX",
            cfg.inference.personal_max().as_secs().to_string(),
        ));
        apid_env.push((
            "ANASTRO_INFERENCE_MACHINE_TOKENS",
            cfg.inference.policy.allow_machine_tokens.to_string(),
        ));
        if !cfg.inference.account_kinds.is_empty() {
            apid_env.push((
                "ANASTRO_INFERENCE_ACCOUNT_KINDS",
                cfg.inference.account_kinds.join(","),
            ));
        }
    }
    // dwfs/1 (§13.10): the lease-signing key, lease timing, and a local store.
    if cfg.filesystem.enabled {
        apid_creds.add(
            layout,
            "dwfs-lease-key",
            anastro_config::DWFS_LEASE_SIGNING_KEY,
            Some("ANASTRO_DWFS_LEASE_KEY_FILE"),
        )?;
        let leases = &cfg.filesystem.leases;
        apid_env.push(("ANASTRO_DWFS_LEASE_TTL", leases.ttl.clone()));
        apid_env.push(("ANASTRO_DWFS_LEASE_RENEW_EVERY", leases.renew_every.clone()));
        apid_env.push(("ANASTRO_DWFS_LEASE_PAUSE_AFTER", leases.pause_after.clone()));
        dwfs_store(
            cfg,
            layout,
            &run("apid"),
            APID,
            &mut files,
            &mut apid_env,
            &mut apid_creds,
        )?;
    }
    // §19: integration credentials sealed with integrations/kek, a wanted
    // secret: without it GitHub, 1Password and MCP servers stay off.
    let integrations = &cfg.integrations;
    let has = |p: &str| layout.secrets_dir.join(p).exists();
    let integrations_on = has(anastro_config::INTEGRATIONS_KEK);
    let opd =
        integrations_on && integrations.onepassword.enabled && has(anastro_config::ONEPASSWORD_KEK);
    if integrations_on {
        apid_creds.add(
            layout,
            "integrations-kek",
            anastro_config::INTEGRATIONS_KEK,
            Some("ANASTRO_INTEGRATIONS_KEK_FILE"),
        )?;
        if has(anastro_config::INTEGRATIONS_PREVIOUS_KEK) {
            apid_creds.add(
                layout,
                "integrations-previous-kek",
                anastro_config::INTEGRATIONS_PREVIOUS_KEK,
                Some("ANASTRO_INTEGRATIONS_PREVIOUS_KEK_FILE"),
            )?;
        }
        apid_env.push(("ANASTRO_GITHUB", integrations.github.enabled.to_string()));
        apid_env.push((
            "ANASTRO_GIT_ENFORCE_BRANCH_PREFIX",
            cfg.git.enforce_branch_prefix.to_string(),
        ));
        apid_env.push((
            "ANASTRO_GITHUB_REQUIRE_USER_ACCESS",
            integrations.github.require_user_access.to_string(),
        ));
        if integrations.mcp.allow_private {
            apid_env.push(("ANASTRO_MCP_ALLOW_PRIVATE", "true".into()));
        } else {
            // The cluster's networks, which MCP servers mustn't point at
            // though they may be public: the private network and this node's.
            let nets: Vec<&str> = cfg
                .network
                .private
                .iter()
                .map(|p| p.cidr.as_str())
                .chain(
                    node.network
                        .interfaces
                        .iter()
                        .flat_map(|i| i.addresses.iter().map(String::as_str)),
                )
                .collect();
            if !nets.is_empty() {
                apid_env.push(("ANASTRO_MCP_CLUSTER_NETWORKS", nets.join(",")));
            }
        }
        if let Some(url) = cfg.cloudflare.public_url() {
            apid_env.push(("ANASTRO_PUBLIC_URL", url));
        }
        if opd {
            apid_env.push(("ANASTRO_OPD_SOCKET", OPD_SOCKET.into()));
        }
    }
    // §11.5: what the tunnel's hooks hostname reaches, on loopback only.
    if cfg.cloudflare.enabled {
        apid_env.push(("ANASTRO_HOOKS_LISTEN", HOOKS_LISTEN.into()));
    }
    // §15.7: the operator's APNs key, for phones' notifications.
    if let Some(apns) = &cfg.push.apns {
        apid_creds.add(
            layout,
            "apns-key",
            apns.key.path(),
            Some("ANASTRO_APNS_KEY_FILE"),
        )?;
        apid_env.push(("ANASTRO_APNS_TEAM_ID", apns.team_id.clone()));
        apid_env.push(("ANASTRO_APNS_KEY_ID", apns.key_id.clone()));
        apid_env.push(("ANASTRO_APNS_TOPIC", apns.bundle_id.clone()));
    }
    // §8.2: the cluster secret store, which apid serves through secretd.
    let secretd = secretd_runs(cfg, layout);
    if secretd {
        apid_env.push(("ANASTRO_SECRETD_SOCKET", SECRETD_SOCKET.into()));
    }
    // §14.9: threads run in the agents sidecar beside apid. It shares apid's
    // database role for now.
    let agents = cfg.pidurable.enabled && cfg.pidurable.database == PiDatabase::Builtin;
    if agents {
        apid_env.push(("ANASTRO_AGENTS_URL", format!("http://{AGENTS_LISTEN}")));
        apid_env.push(("ANASTRO_AGENTS_TOKEN", layout.agents_token.clone()));
        apid_env.push(("ANASTRO_AGENTS_SOCKET", AGENTS_API_SOCKET.into()));
        apid_env.push((
            "ANASTRO_THREADS_DEFAULT_ACCESS",
            match cfg.threads.default_access {
                AccessMode::Full => "full",
                AccessMode::Supervised => "supervised",
            }
            .into(),
        ));
        if let Some(grace) = &cfg.pidurable.steer_grace {
            apid_env.push(("ANASTRO_STEER_GRACE", grace.clone()));
        }
        if cfg.threads.archive_after_settled != "off" {
            apid_env.push((
                "ANASTRO_ARCHIVE_AFTER_SETTLED",
                cfg.threads.archive_after_settled.clone(),
            ));
        }
        let (host, port) = AGENTS_LISTEN.split_once(':').expect("host:port");
        let mut env = vec![
            ("ANASTRO_AGENTS_HOST", host.to_owned()),
            ("ANASTRO_AGENTS_PORT", port.to_owned()),
            ("ANASTRO_AGENTS_TOKEN", layout.agents_token.clone()),
            ("ANASTRO_APID_AGENTS_SOCKET", AGENTS_API_SOCKET.to_owned()),
        ];
        if let Some((_, url)) = apid_env.iter().find(|(k, _)| *k == "ANASTRO_DATABASE_URL") {
            env.push(("ANASTRO_DATABASE_URL", url.clone()));
        }
        if let Some(retention) = &cfg.pidurable.rolled_back_retention {
            let ms = humantime::parse_duration(retention)?.as_millis();
            env.push(("ANASTRO_ROLLED_BACK_RETENTION_MS", ms.to_string()));
        }
        let mut creds = Credentials::new(AGENTS);
        if ha {
            creds.add(
                layout,
                "db-password",
                "postgres/anastro",
                Some("ANASTRO_DATABASE_PASSWORD_FILE"),
            )?;
        }
        files.push(creds.file(layout, CREDENTIALS_CONF));
        files.push(File {
            path: run("agents/agents.env"),
            content: env_file(&env),
            mode: 0o640,
            group: Some("anastro-agents"),
            unit: Some(AGENTS),
        });
    }

    // §18.9: [auth], and the recovery key's public half when the node has it.
    let mut auth = crate::auth::settings::AuthFile::from_config(cfg);
    auth.recovery_key = secret(anastro_config::RECOVERY_PUBLIC_KEY).ok();
    auth.recovery_ml_dsa_key = secret(anastro_config::RECOVERY_ML_DSA_KEY).ok();
    // §18.3: the same key, which machined's endpoint and the relay admit, so
    // `anastroctl cluster recover` reaches apid as it.
    files.push(File {
        path: run(RECOVERY_KEY),
        content: format!(
            "# auth/recovery_public_key, rendered by machined\n{}",
            auth.recovery_key
                .as_deref()
                .map(|k| format!("{}\n", k.trim()))
                .unwrap_or_default()
        ),
        mode: 0o644,
        group: None,
        unit: None,
    });
    files.push(File {
        path: run("apid/auth.json"),
        content: serde_json::to_string_pretty(&auth)? + "\n",
        mode: 0o640,
        group: Some("anastro"),
        unit: Some(APID),
    });
    apid_env.push((
        "ANASTRO_AUTH_CONFIG",
        run("apid/auth.json").to_string_lossy().into_owned(),
    ));

    files.push(File {
        path: run("apid/apid.env"),
        content: env_file(&apid_env),
        mode: 0o640,
        group: Some("anastro"),
        unit: Some(APID),
    });
    // Rendered even with nothing in it, so none of an older plan's stays.
    files.push(apid_creds.file(layout, CREDENTIALS_CONF));
    services.push(("apid".into(), APID.into()));

    // §13.13: the built-in key provider, given its keys as systemd
    // credentials, which only it can read. Without them it doesn't run, and
    // the node raises KeyProviderUnavailable.
    if keyd_wanted(cfg) && keyd_missing(cfg, layout).is_empty() {
        let mut creds = Credentials::new(KEYD);
        creds.add(
            layout,
            "root-key",
            anastro_config::DWFS_ROOT_KEY,
            Some("ANASTRO_KEYD_ROOT_KEY_FILE"),
        )?;
        creds.add(
            layout,
            "lease-key",
            anastro_config::DWFS_LEASE_SIGNING_KEY,
            Some("ANASTRO_KEYD_LEASE_KEY_FILE"),
        )?;
        if has(anastro_config::DWFS_PREVIOUS_ROOT_KEY) {
            creds.add(
                layout,
                "previous-root-key",
                anastro_config::DWFS_PREVIOUS_ROOT_KEY,
                Some("ANASTRO_KEYD_PREVIOUS_ROOT_KEY_FILE"),
            )?;
        }
        database(&mut creds, layout, ha.then(|| ha_dsn(&cluster)), cidr)?;
        files.push(creds.file(layout, "50-anastro.conf"));
        services.push(("keyd".into(), KEYD.into()));
    }
    // §8.2: secretd gets the KEK (and, during a rekey, the one before) as
    // credentials only it can read, and no network but the database's.
    if secretd {
        let mut creds = Credentials::new(SECRETD);
        creds.add(
            layout,
            "kek",
            anastro_config::SECRETS_KEK,
            Some("ANASTRO_SECRETD_KEK_FILE"),
        )?;
        if has(anastro_config::SECRETS_PREVIOUS_KEK) {
            creds.add(
                layout,
                "previous-kek",
                anastro_config::SECRETS_PREVIOUS_KEK,
                Some("ANASTRO_SECRETD_PREVIOUS_KEK_FILE"),
            )?;
        }
        database(&mut creds, layout, ha.then(|| ha_dsn(&cluster)), cidr)?;
        files.push(creds.file(layout, "50-anastro.conf"));
        services.push(("secretd".into(), SECRETD.into()));
    }
    // §19.4: opd gets its key as a credential only it can read, and reaches
    // 1Password through its SDK's helper, or the Connect server.
    if opd {
        let mut creds = Credentials::new(OPD);
        creds.add(
            layout,
            "key",
            anastro_config::ONEPASSWORD_KEK,
            Some("ANASTRO_OPD_KEY_FILE"),
        )?;
        if has(anastro_config::ONEPASSWORD_PREVIOUS_KEK) {
            creds.add(
                layout,
                "previous-key",
                anastro_config::ONEPASSWORD_PREVIOUS_KEK,
                Some("ANASTRO_OPD_PREVIOUS_KEY_FILE"),
            )?;
        }
        if !integrations.onepassword.connect_url.is_empty() {
            creds.env(
                "ANASTRO_OPD_CONNECT_URL",
                &integrations.onepassword.connect_url,
            );
        }
        files.push(creds.file(layout, "50-anastro.conf"));
        services.push(("opd".into(), OPD.into()));
        if integrations.onepassword.connect_url.is_empty() {
            services.push(("op-sdk".into(), OP_SDK.into()));
        }
    }
    // schedd reaches the database as apid does.
    let mut schedd_env: Vec<(&str, String)> = apid_env
        .iter()
        .filter(|(k, _)| *k == "ANASTRO_DATABASE_URL")
        .cloned()
        .collect();
    schedd_env.push((
        "ANASTRO_IDLE_SPIN_DOWN",
        cfg.machines.idle_spin_down.clone(),
    ));
    schedd_env.push((
        "ANASTRO_DESTROY_AFTER_ARCHIVE",
        cfg.machines.destroy_after_archive.clone(),
    ));
    let drain = &cfg.machines.drain;
    schedd_env.push(("ANASTRO_DRAIN_PARALLEL", drain.parallel.to_string()));
    schedd_env.push(("ANASTRO_DRAIN_MAX_PAUSE", drain.max_pause.clone()));
    schedd_env.push((
        "ANASTRO_DRAIN_ON_NO_CAPACITY",
        match drain.on_no_capacity {
            anastro_config::OnNoCapacity::Wait => "wait",
            anastro_config::OnNoCapacity::Stop => "stop",
        }
        .into(),
    ));
    schedd_env.push(("ANASTRO_DRAIN_REBALANCE", drain.rebalance.to_string()));
    let mut schedd_creds = Credentials::new(SCHEDD);
    if cfg.filesystem.enabled {
        dwfs_store(
            cfg,
            layout,
            &run("schedd"),
            SCHEDD,
            &mut files,
            &mut schedd_env,
            &mut schedd_creds,
        )?;
    }
    if ha {
        schedd_creds.add(
            layout,
            "db-password",
            "postgres/anastro",
            Some("ANASTRO_DATABASE_PASSWORD_FILE"),
        )?;
    }
    files.push(schedd_creds.file(layout, CREDENTIALS_CONF));
    files.push(File {
        path: run("schedd/schedd.env"),
        content: env_file(&schedd_env),
        mode: 0o640,
        group: Some("anastro"),
        unit: Some(SCHEDD),
    });
    services.push(("schedd".into(), SCHEDD.into()));
    if agents {
        services.push(("agents".into(), AGENTS.into()));
    }

    if cfg.iroh.run_relay {
        let ip = ip.context("iroh.run_relay needs node.network.interfaces[0].addresses")?;
        let operators = run("relay-operators");
        files.push(File {
            path: run("relay.env"),
            content: env_file(&[
                ("ANASTRO_RELAY_LISTEN", format!("{ip}:3340")),
                ("ANASTRO_RELAY_OPERATORS", operators.display().to_string()),
                (
                    "ANASTRO_RELAY_NODES",
                    run(RELAY_NODES).display().to_string(),
                ),
                (
                    "ANASTRO_RELAY_RECOVERY",
                    run(RECOVERY_KEY).display().to_string(),
                ),
            ]),
            mode: 0o644,
            group: None,
            unit: Some(RELAY),
        });
        // Followed by the relay, so operators, and CI's deploy and plan keys
        // (§4.4), can reach the node through it whatever state the cluster's
        // database is in.
        files.push(File {
            path: operators,
            content: format!(
                "# cluster.operator_keys, deploy_keys and plan_keys, rendered by machined\n{}",
                cfg.cluster
                    .operator_keys
                    .iter()
                    .chain(&cfg.cluster.deploy_keys)
                    .chain(&cfg.cluster.plan_keys)
                    .map(|k| format!("{k}\n"))
                    .collect::<String>()
            ),
            mode: 0o644,
            group: None,
            unit: None,
        });
        files.push(File {
            path: layout.unit_dir.join(format!("{RELAY}.d/50-anastro.conf")),
            content: format!(
                "[Service]\nIPAddressAllow={}\n",
                cidr.context("iroh.run_relay needs network.private.cidr")?
            ),
            mode: 0o644,
            group: None,
            unit: Some(RELAY),
        });
        services.push(("relay".into(), RELAY.into()));
    }

    let tunnel = if cfg.cloudflare.enabled {
        let tunnel = cloudflared(cfg, layout)?;
        files.extend(tunnel.files.iter().cloned());
        services.push(("cloudflared".into(), CLOUDFLARED.into()));
        Some(tunnel)
    } else {
        None
    };

    if node.roles.contains(&Role::Worker) {
        worker(cfg, node, layout, true, &mut files, &mut services)?;
    }
    let storage = storage(cfg, node, ip, layout, &mut files, &mut services)?;

    let ports = if storage {
        format!("{PRIVATE_PORTS}, {GARAGE_PORTS}")
    } else {
        PRIVATE_PORTS.to_owned()
    };
    let firewall = match (cidr, &tunnel) {
        (Some(cidr), t) => Some(firewall_table(
            &private_chain(cidr, &ports),
            t.as_ref().map_or("", |t| t.egress.as_str()),
        )),
        (None, Some(t)) => Some(firewall_table("", &t.egress)),
        (None, None) => None,
    };

    Ok(Plan {
        node: node.name.clone(),
        ha,
        ip,
        services,
        files,
        firewall,
        secure_boot: node.boot.secure_boot,
        peers: cluster,
        major,
        pg_bin,
        pgdata: if ha {
            patroni_pgdata(prefix.as_deref())
        } else {
            single_pgdata(major)
        },
        walg_prefix: prefix,
    })
}

/// How `keyd` and `secretd` reach the database: as `apid` does, with the
/// password as a credential under Patroni, whose network the unit may then
/// reach.
fn database(
    creds: &mut Credentials,
    layout: &Layout,
    ha_dsn: Option<String>,
    cidr: Option<&str>,
) -> anyhow::Result<()> {
    match ha_dsn {
        Some(dsn) => {
            creds.add(
                layout,
                "db-password",
                "postgres/anastro",
                Some("ANASTRO_DATABASE_PASSWORD_FILE"),
            )?;
            creds.env("ANASTRO_DATABASE_URL", &dsn);
            creds.line(&format!(
                "IPAddressAllow={}",
                cidr.context("HA mode needs network.private.cidr")?
            ));
        }
        None => creds.env(
            "ANASTRO_DATABASE_URL",
            "postgres:///anastro?host=/run/postgresql&user=anastro",
        ),
    }
    Ok(())
}

/// The config has the filesystem on with the built-in key provider (§2.1).
pub fn keyd_wanted(cfg: &Config) -> bool {
    cfg.filesystem.enabled && cfg.filesystem.keys.provider == anastro_config::KeyProvider::Builtin
}

/// The node runs `secretd` (§8.2): `[secrets] store` is on and the node
/// holds the KEK (and, in HA, the database password). Without the KEK the
/// store is unavailable, and nothing else waits on it.
pub fn secretd_runs(cfg: &Config, layout: &Layout) -> bool {
    let has = |p: &str| layout.secrets_dir.join(p).exists();
    controlplane(cfg)
        && cfg.secrets.store
        && has(anastro_config::SECRETS_KEK)
        && (!ha(cfg) || has("postgres/anastro"))
}

/// The secrets `keyd` needs that the node lacks (§13.13).
pub fn keyd_missing(cfg: &Config, layout: &Layout) -> Vec<&'static str> {
    let mut needs = vec![
        anastro_config::DWFS_ROOT_KEY,
        anastro_config::DWFS_LEASE_SIGNING_KEY,
    ];
    if ha(cfg) {
        needs.push("postgres/anastro");
    }
    needs
        .into_iter()
        .filter(|p| !layout.secrets_dir.join(p).exists())
        .collect()
}

/// The rules that let `cidr` reach `ports` (§11.1).
fn private_firewall(cidr: &str, ports: &str) -> String {
    firewall_table(&private_chain(cidr, ports), "")
}

fn private_chain(cidr: &str, ports: &str) -> String {
    format!(
        "  chain private {{\n    type filter hook input priority -10; policy accept;\n    ip saddr {cidr} tcp dport {{ {ports} }} meta mark set {PRIVATE_MARK}\n  }}\n"
    )
}

/// `machined`'s table, replaced whole each time it's loaded.
fn firewall_table(private: &str, egress: &str) -> String {
    format!(
        "table inet anastro\ndelete table inet anastro\ntable inet anastro {{\n{private}{egress}}}\n"
    )
}

/// `cloudflared`'s files, and the rules for what it may reach (§11.5).
struct Tunnel {
    files: Vec<File>,
    egress: String,
}

/// A locally managed tunnel: its ingress is this, not the dashboard's. The
/// hooks hostname reaches `apid`'s hooks listener here; each control-plane
/// node's relay hostname, that node's relay on the private network, so any
/// node's connector carries any relay (§11.3); everything else is a 404.
fn cloudflared(cfg: &Config, layout: &Layout) -> anyhow::Result<Tunnel> {
    let cf = &cfg.cloudflare;
    let id = cf.tunnel_id.as_deref().context("cloudflare.tunnel_id")?;
    let hooks = cf
        .hooks_hostname
        .as_deref()
        .context("cloudflare.hooks_hostname")?;
    let credentials = cf.credentials.as_ref().context("cloudflare.credentials")?;
    let members = cfg.network.private.as_ref().map(|p| &p.members);
    let mut ingress = format!("  - hostname: {hooks}\n    service: http://{HOOKS_LISTEN}\n");
    let mut targets = Vec::new();
    if cfg.iroh.run_relay {
        for (name, url) in &cfg.iroh.control_plane_relays {
            let host = url
                .strip_prefix("https://")
                .map(|h| h.trim_end_matches('/'))
                .with_context(|| format!("{name}'s relay_url {url:?} isn't https"))?;
            let address = members
                .and_then(|m| m.get(name))
                .with_context(|| format!("network.private.members has no {name}"))?;
            ingress.push_str(&format!(
                "  - hostname: {host}\n    service: http://{address}:3340\n"
            ));
            targets.push(address.clone());
        }
    }
    let config = format!(
        "# Rendered by machined from [cloudflare] (§11.5).\ntunnel: {id}\ncredentials-file: /run/credentials/{CLOUDFLARED}/tunnel\nno-autoupdate: true\nmetrics: {CLOUDFLARED_METRICS}\ningress:\n{ingress}  - service: http_status:404\n"
    );
    let mut creds = Credentials::new(CLOUDFLARED);
    creds.add(layout, "tunnel", credentials.path(), None)?;
    let port = HOOKS_LISTEN.rsplit(':').next().unwrap_or_default();
    let relays = if targets.is_empty() {
        String::new()
    } else {
        format!(
            "    ip daddr {{ {} }} tcp dport 3340 accept\n",
            targets.join(", ")
        )
    };
    // Cloudflare's edge on 7844 and its API on 443, DNS, and exactly its
    // ingress: nothing else on loopback or any private network, so whoever
    // runs the tunnel's account can't route a hostname to etcd or Patroni.
    let egress = format!(
        "  chain output {{\n    type filter hook output priority 0; policy accept;\n    meta skuid \"{CLOUDFLARED_USER}\" jump cloudflared\n  }}\n  chain cloudflared {{\n    ct state established,related accept\n    oif \"lo\" tcp dport {port} accept\n{relays}    meta l4proto {{ tcp, udp }} th dport 53 accept\n    ip daddr {{ 0.0.0.0/8, 10.0.0.0/8, 100.64.0.0/10, 127.0.0.0/8, 169.254.0.0/16, 172.16.0.0/12, 192.168.0.0/16, 224.0.0.0/4 }} drop\n    ip6 daddr {{ ::1, fc00::/7, fe80::/10, ff00::/8 }} drop\n    tcp dport {{ 443, 7844 }} accept\n    udp dport 7844 accept\n    drop\n  }}\n"
    );
    Ok(Tunnel {
        files: vec![
            File {
                path: layout.run_dir.join(CLOUDFLARED_CONFIG),
                content: config,
                mode: 0o644,
                group: None,
                unit: Some(CLOUDFLARED),
            },
            creds.file(layout, CREDENTIALS_CONF),
        ],
        egress,
    })
}

/// While the tunnel is on (§11.5): stop this node's `cloudflared` when its
/// hooks listener fails `/healthz`, so the tunnel's other connectors take
/// its traffic, and start it again once it answers.
pub(super) async fn tunnel_watchdog(cfg: &Config, http: &reqwest::Client) -> anyhow::Result<()> {
    if !cfg.cloudflare.enabled || !cfg.cloudflare.healthz_watchdog || !controlplane(cfg) {
        return Ok(());
    }
    let healthy = http
        .get(format!("http://{HOOKS_LISTEN}/healthz"))
        .send()
        .await
        .is_ok_and(|r| r.status().is_success());
    let active = Command::new("systemctl")
        .args(["is-active", "--quiet", CLOUDFLARED])
        .status()
        .await?
        .success();
    if !healthy && active {
        tracing::warn!("the hooks listener fails /healthz; stopping cloudflared");
        run(Command::new("systemctl").args(["stop", "--no-block", CLOUDFLARED])).await?;
    } else if healthy && !active {
        tracing::info!("the hooks listener answers /healthz; starting cloudflared");
        run(Command::new("systemctl").args(["start", "--no-block", CLOUDFLARED])).await?;
    }
    Ok(())
}

/// A node without the control plane (§2.3, §4.3): no Postgres, etcd,
/// `apid`, `schedd` or relay. A worker runs the host agent and `dwfsd`,
/// which registers with the control-plane nodes its signed config names,
/// like a converged node's; a storage node, Garage and its gateway.
fn worker_only(
    cfg: &Config,
    node: &anastro_config::Node,
    ip: Option<IpAddr>,
    layout: &Layout,
) -> anyhow::Result<Plan> {
    if !node.roles.contains(&Role::Worker) && !node.roles.contains(&Role::Storage) {
        bail!(
            "{} has none of the controlplane, worker and storage roles",
            node.name
        );
    }
    let mut files = Vec::new();
    let mut services = Vec::new();
    if node.roles.contains(&Role::Worker) {
        worker(cfg, node, layout, false, &mut files, &mut services)?;
    }
    let storage = storage(cfg, node, ip, layout, &mut files, &mut services)?;
    let firewall = cfg
        .network
        .private
        .as_ref()
        .filter(|_| storage)
        .map(|p| private_firewall(&p.cidr, GARAGE_PORTS));
    let major = layout.default_major();
    Ok(Plan {
        node: node.name.clone(),
        ha: false,
        ip,
        services,
        files,
        firewall,
        secure_boot: node.boot.secure_boot,
        peers: Vec::new(),
        major,
        pg_bin: layout.postgres_bin.clone(),
        pgdata: single_pgdata(major),
        walg_prefix: None,
    })
}

/// The OS keeps this much of a worker node's memory, beyond what Postgres
/// reserves on a converged node (§2.3, validation).
pub const OS_MEMORY: u64 = 2 << 30;

/// What Postgres reserves of a converged node's memory (§2.3, §6.3):
/// `postgres.memory`, an amount or a share; `auto` is its `shared_buffers`,
/// a quarter of the node's memory.
pub fn postgres_memory(cfg: &Config, total: u64) -> anyhow::Result<u64> {
    match cfg.postgres.memory.trim() {
        "auto" => Ok(total / 4),
        m => share(total, m).with_context(|| format!("postgres.memory {m:?}")),
    }
}

/// What machines may use of a worker node's `total` memory: `max_memory`,
/// which must leave Postgres's reservation (on a converged node) and 2 GiB
/// for the OS; unset, all that's left of it.
pub fn workload_memory(cfg: &Config, converged: bool, total: u64) -> anyhow::Result<u64> {
    let reserved = if converged {
        postgres_memory(cfg, total)?
    } else {
        0
    };
    let left = total.saturating_sub(reserved + OS_MEMORY);
    let worker = cfg.node.as_ref().and_then(|n| n.worker.as_ref());
    let Some(max) = worker.and_then(|w| w.max_memory.as_deref()) else {
        anyhow::ensure!(
            left > 0,
            "the node's {} GiB of memory leave machines nothing after {} GiB for Postgres and 2 GiB for the OS",
            gib(total),
            gib(reserved)
        );
        return Ok(left);
    };
    let bytes = share(total, max).with_context(|| format!("node.worker.max_memory {max:?}"))?;
    anyhow::ensure!(
        bytes <= left,
        "node.worker.max_memory {max:?} is {} GiB of the node's {}: with {} GiB for Postgres, it must leave 2 GiB for the OS, so at most {} GiB",
        gib(bytes),
        gib(total),
        gib(reserved),
        gib(left)
    );
    Ok(bytes)
}

fn gib(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / f64::from(1u32 << 30))
}

/// `"60%"` of `total`, or an amount in binary units (`"8G"`, `"512MiB"`).
fn share(total: u64, s: &str) -> anyhow::Result<u64> {
    let s = s.trim();
    if let Some(pct) = s.strip_suffix('%') {
        let pct: f64 = pct.trim().parse()?;
        anyhow::ensure!((0.0..=100.0).contains(&pct), "not a share");
        return Ok((total as f64 * pct / 100.0) as u64);
    }
    let digits = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (n, unit) = s.split_at(digits);
    let n: u64 = n.parse().context("not an amount")?;
    let shift = match unit.trim().trim_end_matches(['B', 'i']) {
        "" => 0,
        "K" | "k" => 10,
        "M" => 20,
        "G" => 30,
        "T" => 40,
        u => bail!("unknown unit {u:?}"),
    };
    n.checked_mul(1 << shift).context("too large")
}

/// The node's memory, from `/proc/meminfo`.
pub fn memory_total(meminfo: &Path) -> anyhow::Result<u64> {
    let text = std::fs::read_to_string(meminfo)
        .with_context(|| format!("reading {}", meminfo.display()))?;
    text.lines()
        .find_map(|l| l.strip_prefix("MemTotal:"))
        .and_then(|v| v.trim().strip_suffix("kB")?.trim().parse::<u64>().ok())
        .map(|kb| kb * 1024)
        .with_context(|| format!("{}: no MemTotal", meminfo.display()))
}

/// A worker node's host agent, `dwfsd`, and the slice its machines run in
/// (§2.3): `vm_disk` (or, without one, a capped share of the node's own
/// disk), the caps, and the cluster's network kept out of the machines'
/// reach. On a converged node the control plane keeps what it needs:
/// `system.slice` is guaranteed Postgres's memory and outweighs the machines
/// for CPU and I/O, and Postgres and etcd outweigh the rest of it for I/O.
fn worker(
    cfg: &Config,
    node: &anastro_config::Node,
    layout: &Layout,
    converged: bool,
    files: &mut Vec<File>,
    services: &mut Vec<(String, String)>,
) -> anyhow::Result<()> {
    let worker = node.worker.clone().unwrap_or_default();
    let total = memory_total(&layout.meminfo)?;
    let memory = workload_memory(cfg, converged, total)?;
    let mut env = Vec::new();
    env.push(("ANASTRO_DEDICATED_WORKER", (!converged).to_string()));
    if !worker.capabilities.is_empty() {
        env.push(("ANASTRO_HOST_CAPABILITIES", worker.capabilities.join(",")));
    }
    if !worker.devices.is_empty() {
        env.push((
            "ANASTRO_HOST_DEVICES",
            worker
                .devices
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(","),
        ));
    }
    match &worker.vm_disk {
        Some(disk) => env.push(("ANASTRO_VM_DISK", disk.clone())),
        None => env.push(("ANASTRO_VM_DIR_CAP", VM_DIR_CAP.into())),
    }
    if let Some(c) = &worker.max_cpu {
        env.push(("ANASTRO_MAX_CPU", c.clone()));
    }
    env.push(("ANASTRO_MAX_MEMORY", memory.to_string()));
    if let Some(private) = &cfg.network.private {
        env.push(("ANASTRO_DENY_EGRESS", private.cidr.clone()));
    }
    if !worker.taints.is_empty() {
        env.push(("ANASTRO_HOST_TAINTS", worker.taints.join(",")));
    }
    let nix = &cfg.machines.nix;
    env.push(("ANASTRO_NIX_SUBSTITUTERS", nix.substituters.join(" ")));
    env.push((
        "ANASTRO_NIX_TRUSTED_PUBLIC_KEYS",
        nix.trusted_public_keys.join(" "),
    ));
    // The egress proxy first: the host agent sends machines' connections to it.
    let pf = &cfg.machines.package_firewall;
    let egress = pf.enabled && layout.egress;
    if egress {
        env.push(("ANASTRO_PACKAGE_FIREWALL", "true".into()));
        let vars = [
            ("ANASTRO_PACKAGE_COOLDOWN", pf.cooldown.clone()),
            (
                "ANASTRO_PACKAGE_COOLDOWN_EXEMPT",
                pf.cooldown_exempt.join(","),
            ),
            ("ANASTRO_PACKAGE_FAIL_OPEN", pf.fail_open.to_string()),
            ("ANASTRO_NPM_UPSTREAM", pf.upstream.npm.clone()),
            ("ANASTRO_PYPI_UPSTREAM", pf.upstream.pypi.clone()),
            (
                "ANASTRO_PYPI_FILES_UPSTREAM",
                pf.upstream.pypi_files.clone(),
            ),
            (
                "ANASTRO_CRATES_INDEX_UPSTREAM",
                pf.upstream.crates_index.clone(),
            ),
            ("ANASTRO_CRATES_UPSTREAM", pf.upstream.crates.clone()),
            ("ANASTRO_GO_UPSTREAM", pf.upstream.go.clone()),
            ("ANASTRO_RUBYGEMS_UPSTREAM", pf.upstream.rubygems.clone()),
            ("ANASTRO_MAVEN_UPSTREAM", pf.upstream.maven.clone()),
        ];
        files.push(File {
            path: layout.run_dir.join("egress.env"),
            content: env_file(&vars),
            mode: 0o644,
            group: None,
            unit: Some(EGRESS),
        });
        services.push(("egress".into(), EGRESS.into()));
    }
    files.push(File {
        path: layout.run_dir.join("hostagent.env"),
        content: env_file(&env),
        mode: 0o644,
        group: None,
        unit: Some(HOSTAGENT),
    });
    let mut slice = String::from("[Slice]\n");
    if let Some(c) = &worker.max_cpu {
        // CPUQuota is per CPU: 100% is one.
        let cpus = std::thread::available_parallelism().map_or(1, |n| n.get()) as f64;
        let share = match c.trim().strip_suffix('%') {
            Some(pct) => pct.trim().parse::<f64>().map(|p| p * cpus),
            None => c.trim().parse::<f64>().map(|n| n * 100.0),
        }
        .with_context(|| format!("node.worker.max_cpu {c:?}: a share (50%) or a count"))?;
        slice += &format!("CPUQuota={}%\n", share.round() as u64);
    }
    slice += &format!("MemoryMax={memory}\n");
    files.push(File {
        path: layout
            .unit_dir
            .join(format!("{WORKLOADS}.d/50-anastro.conf")),
        content: slice,
        mode: 0o644,
        group: None,
        unit: None,
    });
    if converged {
        files.push(File {
            path: layout.unit_dir.join("system.slice.d/50-anastro.conf"),
            content: format!(
                "[Slice]\nCPUWeight=1000\nIOWeight=1000\nMemoryMin={}\n",
                postgres_memory(cfg, total)?
            ),
            mode: 0o644,
            group: None,
            unit: None,
        });
        let units: &[&str] = if ha(cfg) {
            &[PATRONI, ETCD]
        } else {
            &[POSTGRESQL]
        };
        for unit in units {
            files.push(File {
                path: layout.unit_dir.join(format!("{unit}.d/50-anastro-io.conf")),
                content: "[Service]\nIOWeight=1000\n".into(),
                mode: 0o644,
                group: None,
                unit: None,
            });
        }
    }
    // dwfsd first: the host agent mounts workspaces through it.
    if cfg.filesystem.enabled && layout.dwfsd {
        services.push(("dwfsd".into(), DWFSD.into()));
    }
    services.push(("hostagent".into(), HOSTAGENT.into()));
    Ok(())
}

/// Garage and its gateway on a storage node with a `garage` store (§12.5);
/// whether it runs them.
fn storage(
    cfg: &Config,
    node: &anastro_config::Node,
    ip: Option<IpAddr>,
    layout: &Layout,
    files: &mut Vec<File>,
    services: &mut Vec<(String, String)>,
) -> anyhow::Result<bool> {
    let Some(store) = anastro_config::garage_store(cfg) else {
        return Ok(false);
    };
    if !node.roles.contains(&Role::Storage) {
        return Ok(false);
    }
    let replication = cfg.storage[store].replication();
    let org_quota = cfg.storage[store].org_quota_bytes();
    let peers = cfg.storage_nodes.len().saturating_sub(1);
    // Garage RPC is reachable by storage peers. The credential-bearing admin
    // API is always local; peer discovery crosses the authenticated iroh link.
    let public = match ip {
        Some(ip) if peers != 0 => ip.to_string(),
        _ => "127.0.0.1".to_owned(),
    };
    let creds_dir = format!("/run/credentials/{GARAGE}");
    let garage = format!(
        "# Rendered by machined (§12.5).\n\
         metadata_dir = \"{GARAGE_DIR}/meta\"\n\
         data_dir = \"{GARAGE_DIR}/data\"\n\
         db_engine = \"lmdb\"\n\
         metadata_auto_snapshot_interval = \"6h\"\n\
         replication_factor = {replication}\n\
         rpc_bind_addr = \"[::]:3901\"\n\
         rpc_public_addr = \"{}\"\n\
         rpc_secret_file = \"{creds_dir}/rpc-secret\"\n\
         \n[s3_api]\n\
         s3_region = \"{}\"\n\
         api_bind_addr = \"127.0.0.1:3900\"\n\
         \n[admin]\n\
         api_bind_addr = \"127.0.0.1:3903\"\n\
         admin_token_file = \"{creds_dir}/admin-token\"\n",
        if public.contains(':') {
            format!("[{public}]:3901")
        } else {
            format!("{public}:3901")
        },
        anastro_config::GARAGE_REGION,
    );
    let dir = layout.run_dir.join("garage");
    files.push(File {
        path: dir.join("garage.toml"),
        content: garage,
        mode: 0o644,
        group: None,
        unit: Some(GARAGE),
    });
    let secret = |name: &str| format!("storage/{store}/{name}");
    let mut creds = Credentials::new(GARAGE);
    creds.add(layout, "rpc-secret", &secret("garage_rpc_secret"), None)?;
    creds.add(layout, "admin-token", &secret("garage_admin_token"), None)?;
    let generation = secret(anastro_config::GARAGE_CREDENTIAL_GENERATION);
    if layout.secrets_dir.join(&generation).exists() {
        creds.add(
            layout,
            "credential-generation",
            &generation,
            Some("ANASTRO_GARAGE_CREDENTIAL_GENERATION"),
        )?;
    }
    files.push(creds.file(layout, CREDENTIALS_CONF));

    let st = &node.storage;
    let mut env = vec![
        ("ANASTRO_OBJECTS_STORE", store.to_owned()),
        ("ANASTRO_OBJECTS_SOCKET", OBJECTS_SOCKET.to_owned()),
        (
            "ANASTRO_OBJECTS_NODES",
            layout.run_dir.join(OBJECTS_NODES).display().to_string(),
        ),
        (
            "ANASTRO_OBJECTS_STORAGE_NODES",
            layout.run_dir.join(STORAGE_NODES).display().to_string(),
        ),
        (
            "ANASTRO_OBJECTS_ADMIN_SOCKET",
            GARAGE_ADMIN_SOCKET.to_owned(),
        ),
        (
            "ANASTRO_OBJECTS_ADMIN_DIAL_SOCKET",
            GARAGE_ADMIN_DIAL_SOCKET.to_owned(),
        ),
        ("ANASTRO_OBJECTS_DATA", GARAGE_DIR.to_owned()),
        ("ANASTRO_OBJECTS_NODE", node.name.clone()),
        (
            "ANASTRO_OBJECTS_ZONE",
            st.zone.clone().unwrap_or_else(|| node.name.clone()),
        ),
        (
            "ANASTRO_OBJECTS_CAPACITY",
            st.capacity.clone().unwrap_or_else(|| "90%".into()),
        ),
        ("ANASTRO_OBJECTS_ORG_QUOTA_BYTES", org_quota.to_string()),
        (
            "ANASTRO_OBJECTS_EXPECTED_NODES",
            cfg.storage_nodes
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join(","),
        ),
    ];
    if let Some(disk) = &st.objects_disk {
        env.push(("ANASTRO_OBJECTS_DISK", disk.clone()));
    }
    let dir = layout.run_dir.join("objects");
    files.push(File {
        path: dir.join("objects.env"),
        content: env_file(&env),
        mode: 0o644,
        group: None,
        unit: Some(OBJECTS),
    });
    let mut creds = Credentials::new(OBJECTS);
    for name in [anastro_config::GARAGE_GATEWAY_KEY]
        .into_iter()
        .chain(anastro_config::GARAGE_STORAGE_ONLY)
        .filter(|n| *n != "garage_rpc_secret")
    {
        let path = secret(name);
        creds.add(layout, &path.replace('/', "."), &path, None)?;
    }
    for name in [
        anastro_config::GARAGE_PREVIOUS_GATEWAY_KEY,
        anastro_config::GARAGE_PREVIOUS_GATEWAY_UNTIL,
    ] {
        let path = secret(name);
        if layout.secrets_dir.join(&path).exists() {
            creds.add(layout, &path.replace('/', "."), &path, None)?;
        }
    }
    let generation = secret(anastro_config::GARAGE_CREDENTIAL_GENERATION);
    if layout.secrets_dir.join(&generation).exists() {
        creds.add(layout, &generation.replace('/', "."), &generation, None)?;
    }
    if ha(cfg) {
        let private = cfg
            .network
            .private
            .as_ref()
            .context("HA mode needs network.private")?;
        let db_peers = cfg
            .cluster
            .control_plane
            .iter()
            .map(|name| {
                Ok((
                    name.clone(),
                    private
                        .members
                        .get(name)
                        .with_context(|| format!("network.private.members has no {name}"))?
                        .clone(),
                ))
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        creds.add(
            layout,
            "db-password",
            "postgres/anastro",
            Some("ANASTRO_DATABASE_PASSWORD_FILE"),
        )?;
        creds.env("ANASTRO_DATABASE_URL", &ha_dsn(&db_peers));
        creds.line(&format!("IPAddressAllow={}", private.cidr));
    } else {
        anyhow::ensure!(
            node.roles.contains(&Role::Controlplane),
            "a storage-only node needs postgres.mode = \"ha\" for quota accounting"
        );
        creds.env(
            "ANASTRO_DATABASE_URL",
            "postgres:///anastro?host=/run/postgresql&user=anastro",
        );
    }
    creds.env("ANASTRO_OBJECTS_SECRETS", "%d");
    let database_target = if anastro_config::postgres_ha(cfg) {
        let private = cfg
            .network
            .private
            .as_ref()
            .context("a Garage gateway in HA mode needs network.private")?;
        let peers = cfg
            .cluster
            .control_plane
            .iter()
            .map(|name| {
                private
                    .members
                    .get(name)
                    .map(|address| (name.clone(), address.clone()))
                    .with_context(|| format!("network.private.members has no {name}"))
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        Some((ha_dsn(&peers), private.cidr.as_str()))
    } else if node.roles.contains(&Role::Controlplane) {
        None
    } else {
        let private =
            cfg.network.private.as_ref().context(
                "a storage-only Garage gateway with single Postgres needs network.private",
            )?;
        let control = cfg
            .cluster
            .control_plane
            .first()
            .context("the cluster has no control-plane node")?;
        let address = private
            .members
            .get(control)
            .with_context(|| format!("network.private.members has no {control}"))?;
        Some((
            format!("postgres://anastro@{address}:5432/anastro"),
            private.cidr.as_str(),
        ))
    };
    database(
        &mut creds,
        layout,
        database_target.as_ref().map(|(dsn, _)| dsn.clone()),
        database_target.as_ref().map(|(_, cidr)| *cidr),
    )?;
    files.push(creds.file(layout, CREDENTIALS_CONF));
    services.push(("garage".into(), GARAGE.into()));
    services.push(("objects".into(), OBJECTS.into()));
    Ok(true)
}

/// `apid`'s DSN in HA mode: whichever node's Postgres takes writes (§6.2),
/// over TLS. `host` rather than `hostssl` in pg_hba keeps clients from before
/// TLS connecting while a cluster upgrades.
pub(super) fn ha_dsn(peers: &[(String, String)]) -> String {
    format!(
        "postgres://anastro@{}/anastro?target_session_attrs=read-write&sslmode=require",
        peers
            .iter()
            .map(|(_, a)| format!("{a}:5432"))
            .collect::<Vec<_>>()
            .join(",")
    )
}

/// A Patroni cluster's Postgres and REST API ports: 5432 and 8008 for the
/// one writes go to, the next ones up for the other major's.
pub fn patroni_ports(other: bool) -> (u16, u16) {
    if other { (5433, 8009) } else { (5432, 8008) }
}

/// A Patroni cluster on this node: the one writes go to, or the other major's
/// beside it during a major upgrade (§6.5). That one doesn't archive, take
/// the watchdog (only one Patroni can hold it) or create `apid`'s database
/// (it's given blue's schema), and has a socket directory and pgpass of its
/// own.
struct Instance {
    scope: String,
    data_dir: PathBuf,
    bin_dir: PathBuf,
    other: bool,
}

fn patroni(
    cfg: &Config,
    layout: &Layout,
    node: &str,
    ip: IpAddr,
    peers: &[(String, String)],
    cidr: &str,
    inst: &Instance,
) -> String {
    let replicas = peers.len().saturating_sub(1);
    let sync = cfg.postgres.synchronous;
    let (port, api) = patroni_ports(inst.other);
    let (socket, pgpass) = if inst.other {
        ("/run/patroni-other", "/var/lib/patroni/pgpass-other")
    } else {
        ("/run/patroni", "/var/lib/patroni/pgpass")
    };
    let mut doc = json!({
        "scope": inst.scope,
        "name": node,
        "namespace": "/service",
        "restapi": { "listen": format!("{ip}:{api}"), "connect_address": format!("{ip}:{api}") },
        "etcd3": { "hosts": peers.iter().map(|(_, a)| format!("{a}:2379")).collect::<Vec<_>>() },
        "bootstrap": {
            "dcs": {
                "ttl": 30,
                "loop_wait": 10,
                "retry_timeout": 10,
                "maximum_lag_on_failover": 1_048_576,
                // §6.1: quorum = commit waits for at least one replica.
                "synchronous_mode": sync != SyncMode::Off,
                "synchronous_node_count": if sync == SyncMode::All { replicas } else { 1 },
                // A major upgrade replicates logically (§6.5): Patroni would
                // drop its slots as unknown.
                "ignore_slots": [{ "type": "logical" }],
                "postgresql": {
                    "use_pg_rewind": true,
                    "use_slots": true,
                    "parameters": {
                        "max_connections": cfg.postgres.max_connections,
                        "wal_level": "logical",
                        "wal_log_hints": "on",
                        "hot_standby": "on",
                    },
                },
            },
            "initdb": [{ "encoding": "UTF8" }, "data-checksums"],
            "post_bootstrap": layout.post_bootstrap,
        },
        "postgresql": {
            "listen": format!("{ip}:{port}"),
            "connect_address": format!("{ip}:{port}"),
            "data_dir": inst.data_dir,
            "bin_dir": inst.bin_dir,
            "pgpass": pgpass,
            // Replication and pg_rewind cross the network: encrypted, as every
            // client in HA mode is (`ha_dsn`).
            "authentication": {
                "superuser": { "username": "postgres" },
                "replication": { "username": "replicator", "sslmode": "require" },
                "rewind": { "username": "rewind", "sslmode": "require" },
            },
            "parameters": {
                "listen_addresses": format!("{ip},127.0.0.1"),
                "unix_socket_directories": socket,
                "password_encryption": "scram-sha-256",
                "ssl": "on",
                "ssl_cert_file": layout.run_dir.join(PG_TLS_CERT),
                "ssl_key_file": layout.run_dir.join(PG_TLS_KEY),
                "ssl_groups": PG_TLS_GROUPS,
                "ssl_min_protocol_version": "TLSv1.3",
                "archive_mode": if inst.other { "off" } else { "on" },
                "archive_timeout": 60,
                "archive_command": format!("{} wal-push %p", layout.walg.display()),
                // So a subscriber confirms what it applied quickly, at a cutover.
                "wal_receiver_status_interval": if inst.other { 1 } else { 10 },
            },
            "pg_hba": [
                "local all postgres peer map=patroni",
                "host all postgres 127.0.0.1/32 scram-sha-256",
                format!("host all postgres {cidr} scram-sha-256"),
                format!("host all rewind {cidr} scram-sha-256"),
                format!("host replication replicator {cidr} scram-sha-256"),
                format!("host anastro anastro {cidr} scram-sha-256"),
                "host anastro anastro 127.0.0.1/32 scram-sha-256",
            ],
            "pg_ident": ["patroni patroni postgres"],
        },
        "watchdog": { "mode": "required", "device": "/dev/watchdog", "safety_margin": 5 },
    });
    if inst.other || !layout.patroni_watchdog {
        doc["watchdog"] = json!({ "mode": "off" });
    }
    if inst.other
        && let Some(b) = doc["bootstrap"].as_object_mut()
    {
        b.remove("post_bootstrap");
    }
    // YAML is a superset of JSON.
    serde_json::to_string_pretty(&doc).expect("patroni config serializes")
}

/// `KEY="value"` lines for systemd's `EnvironmentFile=` and `sh`'s `.`.
fn env_file(vars: &[(&str, String)]) -> String {
    vars.iter()
        .map(|(k, v)| {
            let v = v
                .replace('\\', r"\\")
                .replace('"', r#"\""#)
                .replace('$', r"\$")
                .replace('`', r"\`");
            format!("{k}=\"{v}\"\n")
        })
        .collect()
}

/// Rendered `.network` files start with this; others in the directory aren't ours.
const NETWORK_PREFIX: &str = "10-anastro-";

/// systemd-networkd files for `node.network.interfaces` (§3). They sort before
/// the image's DHCP-on-every-interface default, so the first match wins.
pub fn network(cfg: &Config, layout: &Layout) -> anyhow::Result<Vec<File>> {
    let Some(node) = &cfg.node else {
        return Ok(Vec::new());
    };
    let mut files = Vec::new();
    for (i, iface) in node.network.interfaces.iter().enumerate() {
        if iface.match_.is_empty() {
            bail!("node.network.interfaces[{i}]: match needs mac or name");
        }
        let mut text = String::from("[Match]\n");
        for (k, v) in &iface.match_ {
            let key = match k.as_str() {
                "mac" => "MACAddress",
                "name" => "Name",
                other => {
                    bail!("node.network.interfaces[{i}].match: unknown key {other:?} (mac, name)")
                }
            };
            text += &format!("{key}={v}\n");
        }
        text += &format!(
            "\n[Network]\nDHCP={}\n",
            if iface.dhcp { "yes" } else { "no" }
        );
        for a in &iface.addresses {
            text += &format!("Address={a}\n");
        }
        if let Some(g) = &iface.gateway {
            text += &format!("Gateway={g}\n");
        }
        for d in &iface.dns {
            text += &format!("DNS={d}\n");
        }
        files.push(File {
            path: layout
                .network_dir
                .join(format!("{NETWORK_PREFIX}{i}.network")),
            content: text,
            mode: 0o644,
            group: None,
            unit: None,
        });
    }
    Ok(files)
}

/// Write the node's network files, drop ones from an older config, and have
/// networkd pick up any change. With `wait`, wait (a while) for each static
/// address to appear, since services bind to them. Returns the files written.
pub async fn network_up(cfg: &Config, layout: &Layout, wait: bool) -> anyhow::Result<Vec<PathBuf>> {
    let files = network(cfg, layout)?;
    let mut changed: Vec<PathBuf> = write(&files)?.into_iter().map(|f| f.path.clone()).collect();
    if let Ok(entries) = std::fs::read_dir(&layout.network_dir) {
        for path in entries.flatten().map(|e| e.path()) {
            let ours = path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(NETWORK_PREFIX));
            if ours && !files.iter().any(|f| f.path == path) {
                std::fs::remove_file(&path)?;
                changed.push(path);
            }
        }
    }
    if !changed.is_empty() {
        run(Command::new("networkctl").arg("reload")).await?;
    }
    if !wait {
        return Ok(changed);
    }
    let want: Vec<String> = cfg
        .node
        .iter()
        .flat_map(|n| &n.network.interfaces)
        .flat_map(|i| &i.addresses)
        .map(|a| a.split('/').next().unwrap_or(a).to_owned())
        .collect();
    for _ in 0..60 {
        let out = Command::new("ip")
            .args(["-j", "addr", "show"])
            .output()
            .await?;
        let have = String::from_utf8_lossy(&out.stdout);
        if want.iter().all(|a| have.contains(&format!("\"{a}\""))) {
            return Ok(changed);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    tracing::warn!(
        addresses = want.join(", "),
        "the node's addresses didn't all come up"
    );
    Ok(changed)
}

/// How often `machined` checks the node against its config.
const CONVERGE: Duration = Duration::from_secs(10);

/// Write the files that differ. Returns the ones it wrote.
pub fn write(files: &[File]) -> anyhow::Result<Vec<&File>> {
    let mut changed = Vec::new();
    for f in files {
        if std::fs::read_to_string(&f.path).ok().as_deref() == Some(f.content.as_str()) {
            continue;
        }
        let dir = f.path.parent().unwrap_or(Path::new("/"));
        std::fs::create_dir_all(dir)?;
        let gid = f.group.map(gid).transpose()?;
        if let Some(gid) = gid {
            chown(dir, Some(0), Some(gid))?;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o750))?;
        }
        let tmp = f.path.with_extension("tmp");
        std::fs::write(&tmp, &f.content)?;
        chown(&tmp, Some(0), gid)?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(f.mode))?;
        std::fs::rename(&tmp, &f.path).with_context(|| format!("writing {}", f.path.display()))?;
        changed.push(f);
    }
    Ok(changed)
}

/// Remove the generated settings and credential sources for Garage after a
/// node loses its storage role. The Garage data directory is retained for a
/// later, explicit drain or re-promotion; none of these runtime files survive
/// the demotion or a reboot.
pub(super) fn remove_storage_runtime(layout: &Layout) -> anyhow::Result<Vec<PathBuf>> {
    let mut removed = Vec::new();
    for path in [
        layout.run_dir.join("garage/garage.toml"),
        layout.run_dir.join("objects/objects.env"),
        layout
            .unit_dir
            .join(format!("{GARAGE}.d/{CREDENTIALS_CONF}")),
        layout
            .unit_dir
            .join(format!("{OBJECTS}.d/{CREDENTIALS_CONF}")),
    ] {
        match std::fs::remove_file(&path) {
            Ok(()) => removed.push(path),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("removing {}", path.display())),
        }
    }
    Ok(removed)
}

/// Refuse a storage-role removal until Garage itself records a bounded end
/// for the key this node currently holds. This is the observable handoff from
/// the staged replacement generation: local process/file cleanup alone cannot
/// revoke a copied key against another Garage node.
pub(super) async fn storage_retirement_ready(cfg: &Config, layout: &Layout) -> anyhow::Result<()> {
    let store = anastro_config::garage_store(cfg).context("no Garage store to retire")?;
    let secret = |name: &str| layout.secrets_dir.join(format!("storage/{store}/{name}"));
    let key_id = std::fs::read_to_string(secret("garage_access_key_id"))
        .context("reading the current Garage access key ID")?;
    let token = std::fs::read_to_string(secret("garage_admin_token"))
        .context("reading the current Garage admin token")?;
    let response = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()?
        .get("http://127.0.0.1:3903/v2/GetKeyInfo")
        .query(&[("id", key_id.trim())])
        .bearer_auth(token.trim())
        .send()
        .await
        .context("verifying Garage key retirement")?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(());
    }
    anyhow::ensure!(
        response.status().is_success(),
        "Garage GetKeyInfo returned {}",
        response.status()
    );
    let value: serde_json::Value = response.json().await?;
    let expiration = value["expiration"]
        .as_str()
        .context("the current Garage key has no expiration; rotate Garage credentials first")?;
    let expiration =
        time::OffsetDateTime::parse(expiration, &time::format_description::well_known::Rfc3339)
            .context("Garage returned an invalid key expiration")?;
    let now = time::OffsetDateTime::now_utc();
    let latest = now
        + Duration::from_secs(anastro_config::GARAGE_KEY_OVERLAP_SECS)
        + Duration::from_secs(30);
    anyhow::ensure!(
        expiration <= latest,
        "the current Garage key remains valid beyond the five-minute retirement bound"
    );
    Ok(())
}

/// Write everything, load the firewall table, and start (or, where its files
/// changed while it ran, restart) each unit.
pub async fn reconcile(plan: &Plan, layout: &Layout) -> anyhow::Result<()> {
    reconcile_peer_tls(plan, layout, false).await
}

/// The explicit recovery path can restart peers whose expired identities have
/// already lost quorum. It never resets member data or changes membership.
pub(super) async fn reconcile_peer_tls(
    plan: &Plan,
    layout: &Layout,
    recover: bool,
) -> anyhow::Result<()> {
    let mut etcd_restart = None;
    if plan.ha
        && !recover
        && plan.files.iter().any(|f| {
            f.unit == Some(ETCD)
                && std::fs::read_to_string(&f.path).ok().as_deref() != Some(f.content.as_str())
        })
        && Command::new("systemctl")
            .args(["is-active", "--quiet", ETCD])
            .status()
            .await?
            .success()
    {
        etcd_restart = Some(super::etcd::lock_restart(&plan.peers, &plan.node).await?);
        super::etcd::quorum_for_peers(&plan.peers, &plan.node, "restarting")
            .await
            .map_err(anyhow::Error::msg)?;
    }
    let written = write(&plan.files)?;
    let changed: BTreeSet<&str> = written.iter().filter_map(|f| f.unit).collect();
    if written.iter().any(|f| f.path.starts_with(&layout.unit_dir)) {
        run(Command::new("systemctl").arg("daemon-reload")).await?;
    }
    if let Some(script) = &plan.firewall {
        load_firewall(script, layout).await?;
    }
    if plan.ha {
        super::etcd::join(plan, layout)
            .await
            .context("joining the etcd cluster")?;
    }
    for (_, unit) in &plan.services {
        if held(unit, layout) {
            tracing::warn!(unit, "held for a restore; not starting it");
            continue;
        }
        let active = Command::new("systemctl")
            .args(["is-active", "--quiet", unit])
            .status()
            .await?
            .success();
        let verb = if active && changed.contains(unit.as_str()) {
            "restart"
        } else {
            "start"
        };
        tracing::info!(unit, verb, "service");
        reset_start_limit(unit).await;
        if unit == ETCD && verb == "restart" && !recover {
            if let Some(lock) = etcd_restart.as_mut() {
                lock.pin().await?;
            }
            run(Command::new("systemctl").args([verb, unit])).await?;
            if let Some(lock) = etcd_restart.take() {
                lock.release().await?;
            }
        } else {
            run(Command::new("systemctl").args([verb, "--no-block", unit])).await?;
        }
    }
    if let Some(lock) = etcd_restart {
        lock.release().await?;
    }
    Ok(())
}

async fn load_firewall(script: &str, layout: &Layout) -> anyhow::Result<()> {
    let path = layout.run_dir.join("firewall.nft");
    std::fs::write(&path, script)?;
    run(Command::new("nft").arg("-f").arg(&path)).await
}

/// Keep the node as its config says, after boot: every few seconds, put back
/// rendered files changed outside `machined`, reload the firewall table if
/// something dropped it (restarting `nftables.service` does), and start units
/// systemd gave up on. A unit someone stopped stays stopped, and a running unit
/// isn't restarted for a file put back: it reads it on its next start. But a
/// running unit whose credentials changed (`anastroctl cluster unseal` sent a new
/// value) restarts to take them (§8.6).
pub fn spawn_converge(state: super::NodeState) {
    let Some(layout) = state.layout.clone() else {
        return;
    };
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .expect("HTTP client");
    let readiness = layout.run_dir.join("readiness.json");
    std::fs::remove_file(&readiness).ok();
    tokio::spawn(async move {
        let mut tracker = ReadinessTracker::default();
        loop {
            tokio::time::sleep(CONVERGE).await;
            // Not while a config is being applied: it renders the files itself.
            let _applying = state.config.applying.lock().await;
            let Some(cfg) = state.config.config() else {
                let report = tracker.record(Some("configuration-missing"));
                let _ = write_readiness(&readiness, &report);
                continue;
            };
            let result = async {
                if let Some(secrets) = &state.secrets {
                    secrets.settle(super::secrets::at_rest(&cfg)).await?;
                }
                super::store_consumers::sync(&state, &layout).await?;
                let plan = plan(&cfg, &layout)?;
                converge(&cfg, &plan, &layout).await?;
                if let Err(e) = tunnel_watchdog(&cfg, &http).await {
                    tracing::warn!(error = format!("{e:#}"), "the tunnel's watchdog");
                }
                if plan.ha {
                    super::etcd::migrate_peer_tls(&plan, &layout).await?;
                }
                mark_healthy(&cfg, &plan, &layout, &http, &mut tracker).await
            }
            .await;
            if let Err(e) = result {
                let report = tracker.record(Some("readiness-converge"));
                let _ = write_readiness(&readiness, &report);
                tracing::error!(error = format!("{e:#}"), "converging the node's services");
            }
        }
    });
}

/// Update the node's role-aware readiness state. Two complete passes create
/// `/run/anastro/healthy`, which blesses a new image (§9.3).
async fn mark_healthy(
    cfg: &Config,
    plan: &Plan,
    layout: &Layout,
    http: &reqwest::Client,
    tracker: &mut ReadinessTracker,
) -> anyhow::Result<()> {
    let readiness = layout.run_dir.join("readiness.json");
    if !readiness.exists() {
        tracker.successes = 0;
    }
    let result = readiness_check(cfg, plan, layout, http).await;
    let report = tracker.record(result.err().as_deref());
    write_readiness(&readiness, &report)?;
    if !report.ready {
        return Ok(());
    }
    let marker = layout.run_dir.join("healthy");
    if marker.exists() {
        return Ok(());
    }
    std::fs::write(&marker, "")?;
    tracing::info!(
        ha = plan.ha,
        "ready: the node passed two complete readiness rounds"
    );
    Ok(())
}

async fn readiness_check(
    cfg: &Config,
    plan: &Plan,
    layout: &Layout,
    http: &reqwest::Client,
) -> Result<(), String> {
    for (_, unit) in &plan.services {
        let active = Command::new("systemctl")
            .args(["is-active", "--quiet", unit])
            .status()
            .await
            .map_err(|_| format!("service:{unit}"))?
            .success();
        if !active {
            return Err(format!("service:{unit}"));
        }
    }
    if plan.secure_boot && !secure_boot_on() {
        tracing::warn!("node.boot.secure_boot is set, but the node booted without Secure Boot");
        return Err("secure-boot".into());
    }
    if !image_security_ok() {
        tracing::warn!("production image security or PCR policy verification failed");
        return Err("image-security".into());
    }
    if let Some(url) = plan.patroni_url() {
        let failing = failing_ha(&url, http).await;
        if !failing.is_empty() {
            tracing::info!(
                failing = failing.join(", "),
                "services up; waiting on the cluster"
            );
            return Err(failing.join(","));
        }
    }
    if plan.services.iter().any(|(name, _)| name == "postgres") {
        let ready = tokio::time::timeout(
            Duration::from_secs(4),
            Command::new("runuser")
                .args([
                    "-u",
                    plan.pg_user(),
                    "--",
                    plan.pg_bin.join("psql").to_string_lossy().as_ref(),
                    "-X",
                    "-qAt",
                    "--host",
                    plan.pg_socket(),
                    // Patroni's pg_hba admits only postgres over the socket
                    // (its OS user maps to that role).
                    "--username",
                    "postgres",
                    "--dbname",
                    "anastro",
                    "--command",
                    "select 1",
                ])
                .status(),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .is_some_and(|s| s.success());
        if !ready {
            return Err("postgres-availability".into());
        }
    }

    let Some(store) = anastro_config::garage_store(cfg) else {
        return Ok(());
    };
    if plan.services.iter().any(|(_, u)| u == OBJECTS)
        && let Some(reason) =
            readiness_failure_at(Path::new(OBJECTS_READINESS), Duration::from_secs(45))
    {
        return Err(reason);
    }
    let has_root = plan.services.iter().any(|(_, u)| u == APID || u == OBJECTS);
    if has_root {
        let root = anastro_objstore::Root::from_config(cfg, store, &layout.secrets_dir)
            .map_err(|_| "garage-credentials".to_owned())?;
        anastro_objstore::readiness_probe(&root, &plan.node)
            .await
            .map_err(|_| "garage-object-roundtrip".to_owned())?;
    } else {
        // Worker-only nodes deliberately have no root Garage credential. An
        // unsigned request must still reach a gateway and produce an HTTP
        // refusal; connection errors and timeouts mean the data path is down.
        if http
            .get(anastro_config::GARAGE_FORWARD_URL)
            .send()
            .await
            .is_err()
        {
            return Err("garage-forwarder".into());
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadinessReport {
    pub version: u8,
    pub ready: bool,
    pub reason: String,
    pub checked_at: i64,
}

#[derive(Default)]
struct ReadinessTracker {
    successes: u8,
}

impl ReadinessTracker {
    fn record(&mut self, failure: Option<&str>) -> ReadinessReport {
        let (ready, reason) = match failure {
            Some(reason) => {
                self.successes = 0;
                (false, reason.to_owned())
            }
            None => {
                self.successes = self.successes.saturating_add(1);
                (
                    self.successes >= 2,
                    if self.successes >= 2 {
                        "ok"
                    } else {
                        "warming-up"
                    }
                    .into(),
                )
            }
        };
        ReadinessReport {
            version: 1,
            ready,
            reason,
            checked_at: time::OffsetDateTime::now_utc().unix_timestamp(),
        }
    }
}

fn write_readiness(path: &Path, report: &ReadinessReport) -> anyhow::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec(report)?)?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644))?;
    std::fs::rename(tmp, path)?;
    Ok(())
}

pub fn readiness_failure_at(path: &Path, max_age: Duration) -> Option<String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(_) => return Some("readiness-starting".into()),
    };
    let report: ReadinessReport = match serde_json::from_slice(&bytes) {
        Ok(report) => report,
        Err(_) => return Some("readiness-invalid".into()),
    };
    let age = time::OffsetDateTime::now_utc().unix_timestamp() - report.checked_at;
    if report.version != 1 || age < 0 || age > max_age.as_secs() as i64 {
        return Some("readiness-stale".into());
    }
    (!report.ready).then_some(report.reason)
}

/// The firmware enforces Secure Boot: it booted only signed code (§3.3).
pub(super) fn secure_boot_on() -> bool {
    // Four bytes of attributes, then 1 for on.
    std::fs::read("/sys/firmware/efi/efivars/SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c")
        .is_ok_and(|v| v.get(4) == Some(&1))
}

fn image_security_ok_at(required: &std::path::Path, passed: &std::path::Path) -> bool {
    !required.exists() || passed.exists()
}

/// Production images create the second marker only after checking Secure Boot,
/// the signed PCR 11 epoch policy, and /var's TPM token.
pub(super) fn image_security_ok() -> bool {
    image_security_ok_at(
        std::path::Path::new("/etc/anastro/production-image"),
        std::path::Path::new("/run/anastro/image-security-ok"),
    )
}

/// What an HA node needs beyond its units running: its etcd member healthy
/// (it has a leader, so quorum), and Patroni ready (`/readiness`: this node
/// leads, or its Postgres replicates and isn't far behind). The names of what
/// isn't.
pub(super) async fn failing_ha(patroni: &str, http: &reqwest::Client) -> Vec<String> {
    let etcd = async {
        let health: serde_json::Value = http
            .get("http://127.0.0.1:2379/health")
            .send()
            .await
            .ok()?
            .json()
            .await
            .ok()?;
        (health["health"] == "true").then_some(())
    };
    let postgres = async {
        let resp = http.get(format!("{patroni}/readiness")).send().await.ok()?;
        resp.status().is_success().then_some(())
    };
    let limit = Duration::from_secs(5);
    let (etcd, postgres) = tokio::join!(
        tokio::time::timeout(limit, etcd),
        tokio::time::timeout(limit, postgres)
    );
    let (etcd, postgres) = (etcd.ok().flatten(), postgres.ok().flatten());
    let mut failing = Vec::new();
    if etcd.is_none() {
        failing.push("etcd-member".to_owned());
    }
    if postgres.is_none() {
        failing.push("postgres-replication".to_owned());
    }
    failing
}

async fn converge(cfg: &Config, plan: &Plan, layout: &Layout) -> anyhow::Result<()> {
    if plan.ha
        && plan.files.iter().any(|f| {
            f.unit == Some(ETCD)
                && std::fs::read_to_string(&f.path).ok().as_deref() != Some(f.content.as_str())
        })
    {
        return reconcile(plan, layout).await;
    }

    for path in network_up(cfg, layout, false).await? {
        tracing::warn!(path = %path.display(), "put back a network file changed outside machined");
    }
    // A file that can't be written is no reason to leave the rest.
    let written = write(&plan.files).unwrap_or_else(|e| {
        tracing::error!(error = format!("{e:#}"), "rendering the node's settings");
        Vec::new()
    });
    let renewed: BTreeSet<&str> = written
        .iter()
        .filter(|f| f.content.starts_with(CREDENTIALS_HEADER))
        .filter_map(|f| f.unit)
        .collect();
    for f in &written {
        if !f.content.starts_with(CREDENTIALS_HEADER) {
            tracing::warn!(path = %f.path.display(), "put back a rendered file changed outside machined");
        }
    }
    if written.iter().any(|f| f.path.starts_with(&layout.unit_dir)) {
        run(Command::new("systemctl").arg("daemon-reload")).await?;
    }
    for unit in renewed {
        let active = Command::new("systemctl")
            .args(["is-active", "--quiet", unit])
            .status()
            .await?
            .success();
        if active && !held(unit, layout) {
            tracing::info!(unit, "restarting with its new credentials");
            run(Command::new("systemctl").args(["restart", "--no-block", unit])).await?;
        }
    }
    if let Some(script) = &plan.firewall {
        let present = Command::new("nft")
            .args(["list", "table", "inet", "anastro"])
            .output()
            .await?
            .status
            .success();
        if !present {
            tracing::warn!("the firewall table was gone; loading it again");
            load_firewall(script, layout).await?;
        }
    }
    for (_, unit) in &plan.services {
        if held(unit, layout) {
            continue;
        }
        let failed = Command::new("systemctl")
            .args(["is-failed", "--quiet", unit])
            .status()
            .await?
            .success();
        if failed {
            tracing::warn!(unit, "systemd gave up on it; starting it again");
            run(Command::new("systemctl").args(["reset-failed", unit])).await?;
            run(Command::new("systemctl").args(["start", "--no-block", unit])).await?;
        }
    }
    Ok(())
}

/// Before a start (or restart) machined decides on: forget the unit's earlier
/// starts, which systemd counts toward its start limit (for Postgres, 5 in
/// about 10 minutes, from nixpkgs), so restores and an upgrade's cutovers in
/// a row aren't refused. A unit that keeps failing by itself still reaches
/// the limit, and `converge` starts it again once it has. It also zeroes the
/// unit's restart count (`NRestarts`).
pub(super) async fn reset_start_limit(unit: &str) {
    if let Err(e) = run(Command::new("systemctl").args(["reset-failed", unit])).await {
        tracing::debug!(unit, error = format!("{e:#}"), "resetting the start limit");
    }
}

/// Patroni, `apid` and `schedd` don't run on a node held for a restore.
pub(super) fn held(unit: &str, layout: &Layout) -> bool {
    (unit == PATRONI || unit == APID || unit == SCHEDD) && layout.restore_hold.exists()
}

async fn run(cmd: &mut Command) -> anyhow::Result<()> {
    let out = cmd.output().await?;
    if !out.status.success() {
        bail!(
            "{:?}: {}",
            cmd.as_std().get_program(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

pub fn gid(group: &str) -> anyhow::Result<u32> {
    let groups = std::fs::read_to_string("/etc/group")?;
    groups
        .lines()
        .filter_map(|l| {
            let mut f = l.split(':');
            Some((f.next()?, f.nth(1)?))
        })
        .find(|(name, _)| *name == group)
        .and_then(|(_, gid)| gid.parse().ok())
        .with_context(|| format!("no group {group}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_image_health_requires_completed_security_check() {
        let dir = tempfile::tempdir().unwrap();
        let required = dir.path().join("production-image");
        let passed = dir.path().join("image-security-ok");
        assert!(image_security_ok_at(&required, &passed));
        std::fs::write(&required, "secure-boot=pcr7+pcr11\n").unwrap();
        assert!(!image_security_ok_at(&required, &passed));
        std::fs::write(&passed, "").unwrap();
        assert!(image_security_ok_at(&required, &passed));
    }

    #[test]
    fn storage_demotion_removes_only_generated_runtime_authority() {
        let dir = tempfile::tempdir().unwrap();
        let mut layout = layout(&dir.path().join("secrets"));
        layout.run_dir = dir.path().join("run");
        layout.unit_dir = dir.path().join("units");
        let paths = [
            layout.run_dir.join("garage/garage.toml"),
            layout.run_dir.join("objects/objects.env"),
            layout
                .unit_dir
                .join(format!("{GARAGE}.d/{CREDENTIALS_CONF}")),
            layout
                .unit_dir
                .join(format!("{OBJECTS}.d/{CREDENTIALS_CONF}")),
        ];
        for path in &paths {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "secret source").unwrap();
        }
        let unrelated = layout
            .unit_dir
            .join("anastro-objects.service.d/operator.conf");
        std::fs::write(&unrelated, "keep").unwrap();
        assert_eq!(remove_storage_runtime(&layout).unwrap().len(), 4);
        assert!(paths.iter().all(|path| !path.exists()));
        assert!(unrelated.exists());
        assert!(remove_storage_runtime(&layout).unwrap().is_empty());
    }

    fn layout(secrets: &Path) -> Layout {
        if secrets.is_dir() {
            std::fs::create_dir_all(secrets.join("etcd")).unwrap();
            for name in ["trusted_ca", "peer_certificate", "peer_key"] {
                std::fs::write(secrets.join("etcd").join(name), format!("fixture-{name}")).unwrap();
            }
        }
        Layout {
            run_dir: "/run/anastro".into(),
            agents_token: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
            secrets_dir: secrets.into(),
            postgres_bin: "/pg/bin".into(),
            postgres_majors: BTreeMap::from([(17, "/pg/bin".into()), (18, "/pg18/bin".into())]),
            postgres_conf: "/pg.conf".into(),
            postgres_state: "/nonexistent/postgres.json".into(),
            post_bootstrap: "/pb".into(),
            walg: "/walg".into(),
            sysupdate: "/sysupdate".into(),
            downloads: "/downloads".into(),
            release_floor: "/release-floor.json".into(),
            restore_hold: "/hold".into(),
            unit_dir: "/run/systemd/system".into(),
            network_dir: "/run/systemd/network".into(),
            apid_control: "/run/anastro-apid/control.sock".into(),
            meminfo: "/nonexistent/meminfo".into(),
            dwfsd: true,
            egress: true,
            patroni_watchdog: true,
        }
    }

    fn cfg(cp: &str, node: &str, extra: &str) -> Config {
        toml::from_str(&format!(
            r#"
            [cluster]
            name = "prod"
            id = "c_1"
            control_plane = [{cp}]
            [network.private]
            cidr = "10.0.0.0/24"
            members = {{ cp1 = "10.0.0.1", cp2 = "10.0.0.2", cp3 = "10.0.0.3" }}
            {extra}
            [node]
            name = "{node}"
            roles = ["controlplane"]
            install_disk = "/dev/vda"
            [[node.network.interfaces]]
            match = {{ mac = "aa:bb:cc:dd:ee:ff" }}
            dhcp = false
            addresses = ["10.0.0.2/24"]
            "#
        ))
        .unwrap()
    }

    #[test]
    fn network_files() {
        let files = network(&cfg(r#""cp1""#, "cp1", ""), &layout(Path::new("/s"))).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(
            files[0].path,
            Path::new("/run/systemd/network/10-anastro-0.network")
        );
        assert_eq!(
            files[0].content,
            "[Match]\nMACAddress=aa:bb:cc:dd:ee:ff\n\n[Network]\nDHCP=no\nAddress=10.0.0.2/24\n"
        );
        let bad = cfg(r#""cp1""#, "cp1", "").node.map(|mut n| {
            n.network.interfaces[0].match_ = [("pci".into(), "x".into())].into();
            n
        });
        let mut c = cfg(r#""cp1""#, "cp1", "");
        c.node = bad;
        assert!(network(&c, &layout(Path::new("/s"))).is_err());
    }

    fn file<'a>(plan: &'a Plan, name: &str) -> &'a File {
        plan.files
            .iter()
            .find(|f| f.path.ends_with(name))
            .unwrap_or_else(|| panic!("no {name}"))
    }

    /// The unit's credentials drop-in (§8.6).
    fn creds<'a>(plan: &'a Plan, unit: &str) -> &'a str {
        let f = file(plan, &format!("{unit}.d/{CREDENTIALS_CONF}"));
        assert_eq!((f.mode, f.group), (0o600, None), "root's alone");
        &f.content
    }

    #[test]
    fn the_tunnel_routes_hooks_and_relays_and_nothing_else() {
        let dir = std::env::temp_dir().join(format!("anastro-svc-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(dir.join("cloudflare")).unwrap();
        std::fs::write(dir.join("cloudflare/tunnel_credentials"), "{}").unwrap();
        let tunnel = "[iroh]\nrun_relay = true\ncontrol_plane_relays = { cp1 = \"https://relay-1.example.com\" }\n[cloudflare]\nenabled = true\ntunnel_id = \"6ff42ae2-765d-4adf-8112-31c55c1551ef\"\ncredentials = \"secret:cloudflare/tunnel_credentials\"\nhooks_hostname = \"hooks.example.com\"";
        let plan = plan(&cfg(r#""cp1""#, "cp1", tunnel), &layout(&dir)).unwrap();
        assert!(
            plan.services
                .contains(&("cloudflared".into(), CLOUDFLARED.into()))
        );
        let yml = &file(&plan, CLOUDFLARED_CONFIG).content;
        assert_eq!(
            yml.lines().skip(1).collect::<Vec<_>>(),
            [
                "tunnel: 6ff42ae2-765d-4adf-8112-31c55c1551ef",
                "credentials-file: /run/credentials/anastro-cloudflared.service/tunnel",
                "no-autoupdate: true",
                "metrics: 127.0.0.1:7447",
                "ingress:",
                "  - hostname: hooks.example.com",
                "    service: http://127.0.0.1:7446",
                "  - hostname: relay-1.example.com",
                "    service: http://10.0.0.1:3340",
                "  - service: http_status:404",
            ]
        );
        assert!(creds(&plan, CLOUDFLARED).contains(&format!(
            "LoadCredential=tunnel:{}",
            dir.join("cloudflare/tunnel_credentials").display()
        )));
        assert!(
            file(&plan, "apid/apid.env")
                .content
                .contains("ANASTRO_HOOKS_LISTEN=\"127.0.0.1:7446\"")
        );
        // cloudflared reaches the hooks listener, the relays and the edge, and
        // nothing else on loopback or a private network.
        let fw = plan.firewall.as_deref().unwrap();
        let at = |needle: &str| fw.find(needle).unwrap_or_else(|| panic!("{needle}\n{fw}"));
        at("meta skuid \"anastro-cloudflared\" jump cloudflared");
        let hooks = at("oif \"lo\" tcp dport 7446 accept");
        let relays = at("ip daddr { 10.0.0.1 } tcp dport 3340 accept");
        let private = at("10.0.0.0/8, 100.64.0.0/10, 127.0.0.0/8");
        let edge = at("tcp dport { 443, 7844 } accept");
        assert!(
            hooks < private && relays < private && private < edge,
            "{fw}"
        );
        assert!(fw.trim_end().ends_with("drop\n  }\n}"), "{fw}");
        assert!(
            fw.contains("chain private"),
            "the private network's rules stay"
        );

        let off = plan_off(&dir);
        assert!(!off.services.iter().any(|(n, _)| n == "cloudflared"));
        assert!(!off.firewall.as_deref().unwrap().contains("skuid"));
        assert!(
            !off.files
                .iter()
                .any(|f| f.path.ends_with(CLOUDFLARED_CONFIG))
        );
    }

    fn plan_off(dir: &Path) -> Plan {
        plan(&cfg(r#""cp1""#, "cp1", ""), &layout(dir)).unwrap()
    }

    #[test]
    fn secrets_go_to_units_as_credentials() {
        let dir = std::env::temp_dir().join(format!("anastro-svc-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(dir.join("postgres")).unwrap();
        for s in ["superuser", "replication", "rewind", "restapi", "anastro"] {
            std::fs::write(dir.join("postgres").join(s), "pw").unwrap();
        }
        let extra = "[pidurable]\nenabled = true";
        let cfg = cfg(r#""cp1", "cp2", "cp3""#, "cp2", extra);
        let plan = plan(&cfg, &layout(&dir)).unwrap();
        // No service gets a copy rendered for its group to read.
        assert!(
            plan.files.iter().all(|f| !f.path.ends_with("db-password")),
            "{:?}",
            plan.files.iter().map(|f| &f.path).collect::<Vec<_>>()
        );
        for unit in [APID, SCHEDD, AGENTS] {
            let conf = creds(&plan, unit);
            assert!(
                conf.contains(&format!(
                    "LoadCredential=db-password:{}/postgres/anastro\n",
                    dir.display()
                )),
                "{unit}: {conf}"
            );
            assert!(
                conf.contains("Environment=\"ANASTRO_DATABASE_PASSWORD_FILE=%d/db-password\"\n")
            );
        }
        let env = &file(&plan, "apid/apid.env").content;
        assert!(!env.contains("PASSWORD"));
        assert!(env.contains("ANASTRO_CLUSTER_ID=\"c_1\""), "{env}");
        // A changed value changes the drop-in, so the unit restarts.
        std::fs::write(dir.join("postgres/anastro"), "pw2").unwrap();
        let after = super::plan(&cfg, &layout(&dir)).unwrap();
        assert_ne!(creds(&plan, APID), creds(&after, APID));
        assert!(!creds(&after, APID).contains("pw2"));
        // Single mode: peer auth, no password, and still a drop-in.
        let single = super::plan(&super::tests::cfg(r#""cp1""#, "cp1", ""), &layout(&dir)).unwrap();
        assert!(!creds(&single, APID).contains("LoadCredential"));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn ha_node() {
        let dir = std::env::temp_dir().join(format!("anastro-svc-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(dir.join("postgres")).unwrap();
        for s in ["superuser", "replication", "rewind", "restapi"] {
            std::fs::write(dir.join("postgres").join(s), format!("{s}-pw\n")).unwrap();
        }
        std::fs::write(dir.join("postgres/anastro"), "a\"$b").unwrap();
        let plan = plan(
            &cfg(r#""cp1", "cp2", "cp3""#, "cp2", "[iroh]\nrun_relay = true"),
            &layout(&dir),
        )
        .unwrap();
        assert!(plan.ha);
        assert_eq!(plan.patroni_url().as_deref(), Some("http://10.0.0.2:8008"));
        let names: Vec<_> = plan.services.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["etcd", "postgres", "apid", "schedd", "relay"]);
        assert!(file(&plan, "etcd.env").content.contains(
            "ETCD_INITIAL_CLUSTER=\"cp1=https://10.0.0.1:2381,cp2=https://10.0.0.2:2381,cp3=https://10.0.0.3:2381\""
        ));
        let yml: serde_json::Value =
            serde_json::from_str(&file(&plan, "patroni.yml").content).unwrap();
        assert_eq!(yml["name"], "cp2");
        assert_eq!(yml["etcd3"]["hosts"][2], "10.0.0.3:2379");
        let env = &file(&plan, "etcd.env").content;
        assert!(env.contains("ETCD_PEER_CLIENT_CERT_AUTH=\"true\""));
        assert!(env.contains("ETCD_PEER_TRUSTED_CA_FILE=\"/run/anastro/etcd-tls/ca.pem\""));
        assert!(env.contains("ETCD_LISTEN_PEER_URLS=\"https://10.0.0.2:2381\""));
        let key = file(&plan, "etcd-tls/peer.key");
        assert_eq!(
            (key.mode, key.group, key.unit),
            (0o640, Some("etcd"), Some(ETCD))
        );
        assert_eq!(key.content, "fixture-peer_key");
        assert!(plan.files.iter().all(|f| !f.path.ends_with("ca.key")));
        let pg_key = file(&plan, PG_TLS_KEY);
        assert_eq!(
            (
                pg_key.mode,
                pg_key.group,
                pg_key.unit,
                pg_key.content.as_str()
            ),
            (0o640, Some("patroni"), None, "fixture-peer_key"),
            "Postgres's TLS key, without a restart when it's renewed"
        );
        let params = &yml["postgresql"]["parameters"];
        assert_eq!(params["ssl"], "on");
        assert_eq!(
            params["ssl_key_file"],
            "/run/anastro/postgres-tls/server.key"
        );
        assert_eq!(params["ssl_groups"], "X25519MLKEM768:X25519:prime256v1");
        assert_eq!(params["ssl_min_protocol_version"], "TLSv1.3");
        let auth = &yml["postgresql"]["authentication"];
        assert_eq!(auth["replication"]["sslmode"], "require");
        assert_eq!(auth["rewind"]["sslmode"], "require");

        assert_eq!(
            yml["postgresql"]["parameters"]["archive_command"],
            "/walg wal-push %p"
        );
        let env = &file(&plan, "patroni.env").content;
        assert!(
            env.contains("PATRONI_SUPERUSER_PASSWORD=\"superuser-pw\""),
            "{env}"
        );
        assert!(env.contains(r#"ANASTRO_DB_PASSWORD="a\"\$b""#), "{env}");
        assert!(
            file(&plan, "apid.env")
                .content
                .contains("postgres://anastro@10.0.0.1:5432,10.0.0.2:5432,10.0.0.3:5432/anastro")
        );
        assert_eq!(
            file(&plan, "relay.env").content,
            "ANASTRO_RELAY_LISTEN=\"10.0.0.2:3340\"\nANASTRO_RELAY_OPERATORS=\"/run/anastro/relay-operators\"\nANASTRO_RELAY_NODES=\"/run/anastro/relay-nodes\"\nANASTRO_RELAY_RECOVERY=\"/run/anastro/recovery-key\"\n"
        );
        assert!(
            plan.firewall
                .as_ref()
                .unwrap()
                .contains("ip saddr 10.0.0.0/24")
        );
        assert_eq!(yml["scope"], "prod");
        assert_eq!(yml["postgresql"]["data_dir"], "/var/lib/patroni/pgdata");
        assert!(
            plan.files
                .iter()
                .all(|f| !f.path.ends_with("patroni-other/patroni.yml"))
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn inference_keys_go_to_apid() {
        let dir = std::env::temp_dir().join(format!("anastro-svc-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(dir.join("inference")).unwrap();
        std::fs::create_dir_all(dir.join("tokens")).unwrap();
        std::fs::write(dir.join("inference/kek"), "kek\n").unwrap();
        std::fs::write(dir.join("tokens/signing_key"), "sig\n").unwrap();
        let extra = "[inference]\nenabled = true\ntoken_ttl = { personal_max = \"12h\" }";
        let with = plan(&cfg(r#""cp1""#, "cp1", extra), &layout(&dir)).unwrap();
        let conf = creds(&with, APID);
        assert!(
            conf.contains(&format!(
                "LoadCredential=inference-kek:{}/inference/kek\n",
                dir.display()
            )),
            "{conf}"
        );
        assert!(conf.contains("Environment=\"ANASTRO_TOKEN_KEY_FILE=%d/token-signing-key\"\n"));
        let env = &file(&with, "apid.env").content;
        assert!(
            env.contains("ANASTRO_INFERENCE_PERSONAL_MAX=\"43200\""),
            "{env}"
        );
        assert!(!conf.contains("PREVIOUS"), "{conf}");
        // During a rotation, the KEK before it too.
        std::fs::write(dir.join("inference/kek_previous"), "old\n").unwrap();
        let rotating = plan(&cfg(r#""cp1""#, "cp1", extra), &layout(&dir)).unwrap();
        assert!(creds(&rotating, APID).contains(
            "Environment=\"ANASTRO_INFERENCE_PREVIOUS_KEK_FILE=%d/inference-previous-kek\"\n"
        ));
        let without = plan(&cfg(r#""cp1""#, "cp1", ""), &layout(&dir)).unwrap();
        assert!(!creds(&without, APID).contains("inference-kek"));
        assert!(!creds(&without, APID).contains("PREVIOUS"));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn apns_key_goes_to_apid() {
        let dir = std::env::temp_dir().join(format!("anastro-svc-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(dir.join("push")).unwrap();
        std::fs::write(dir.join("push/apns_key"), "-----BEGIN PRIVATE KEY-----\n").unwrap();
        let extra = "[push.apns]\nteam_id = \"KNBPD99JQM\"\nkey_id = \"ABC123DEFG\"\nbundle_id = \"com.example.anastro\"\nkey = \"secret:push/apns_key\"";
        let with = plan(&cfg(r#""cp1""#, "cp1", extra), &layout(&dir)).unwrap();
        let conf = creds(&with, APID);
        assert!(
            conf.contains(&format!(
                "LoadCredential=apns-key:{}/push/apns_key\n",
                dir.display()
            )),
            "{conf}"
        );
        assert!(conf.contains("Environment=\"ANASTRO_APNS_KEY_FILE=%d/apns-key\"\n"));
        let env = &file(&with, "apid.env").content;
        for want in [
            "ANASTRO_APNS_TEAM_ID=\"KNBPD99JQM\"",
            "ANASTRO_APNS_KEY_ID=\"ABC123DEFG\"",
            "ANASTRO_APNS_TOPIC=\"com.example.anastro\"",
        ] {
            assert!(env.contains(want), "{want} in {env}");
        }
        let without = plan(&cfg(r#""cp1""#, "cp1", ""), &layout(&dir)).unwrap();
        assert!(!creds(&without, APID).contains("apns-key"));
        assert!(!file(&without, "apid.env").content.contains("APNS"));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn integration_keys_go_to_apid_and_opd() {
        let dir = std::env::temp_dir().join(format!("anastro-svc-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(dir.join("cloudflare")).unwrap();
        std::fs::write(dir.join("cloudflare/tunnel_credentials"), "{}").unwrap();
        let extra = "[cloudflare]\nenabled = true\ntunnel_id = \"6ff42ae2-765d-4adf-8112-31c55c1551ef\"\ncredentials = \"secret:cloudflare/tunnel_credentials\"\nhooks_hostname = \"a.example.com\"\n[integrations.github]\nenabled = true\n[integrations.onepassword]\nenabled = true\nconnect_url = \"https://op.example.com\"";
        // Wanted, not required: without the keys, the node runs without them.
        let without = plan(&cfg(r#""cp1""#, "cp1", extra), &layout(&dir)).unwrap();
        assert!(!file(&without, "apid.env").content.contains("INTEGRATIONS"));
        assert!(!without.services.iter().any(|(n, _)| n == "opd"));

        for p in ["integrations", "onepassword"] {
            std::fs::create_dir_all(dir.join(p)).unwrap();
            std::fs::write(dir.join(p).join("kek"), format!("{p}-kek\n")).unwrap();
        }
        let with = plan(&cfg(r#""cp1""#, "cp1", extra), &layout(&dir)).unwrap();
        assert!(
            creds(&with, APID)
                .contains("Environment=\"ANASTRO_INTEGRATIONS_KEK_FILE=%d/integrations-kek\"\n")
        );
        let env = &file(&with, "apid.env").content;
        for want in [
            "ANASTRO_GITHUB=\"true\"",
            "ANASTRO_PUBLIC_URL=\"https://a.example.com\"",
            "ANASTRO_OPD_SOCKET=\"/run/anastro-opd/opd.sock\"",
            // MCP servers mustn't be on the cluster's networks.
            "ANASTRO_MCP_CLUSTER_NETWORKS=\"10.0.0.0/24,10.0.0.2/24\"",
        ] {
            assert!(env.contains(want), "{want}: {env}");
        }
        assert!(!env.contains("ANASTRO_MCP_ALLOW_PRIVATE"), "{env}");
        let open = format!("{extra}\n[integrations.mcp]\nallow_private = true");
        let open = plan(&cfg(r#""cp1""#, "cp1", &open), &layout(&dir)).unwrap();
        let env = &file(&open, "apid.env").content;
        assert!(env.contains("ANASTRO_MCP_ALLOW_PRIVATE=\"true\""), "{env}");
        assert!(!env.contains("ANASTRO_MCP_CLUSTER_NETWORKS"), "{env}");
        let conf = &file(&with, "anastro-opd.service.d/50-anastro.conf").content;
        assert!(
            conf.contains("onepassword/kek") && conf.contains("op.example.com"),
            "{conf}"
        );
        assert!(with.services.iter().any(|(n, _)| n == "opd"));
        assert!(
            !with.services.iter().any(|(n, _)| n == "op-sdk"),
            "a Connect server instead of the SDK"
        );
        assert!(
            with.files.iter().all(|f| f.content != "onepassword-kek"),
            "opd's key reaches only opd"
        );
        assert!(!conf.contains("PREVIOUS") && !creds(&with, APID).contains("PREVIOUS"));
        // During a rotation, each gets the key before its own too.
        for p in ["integrations", "onepassword"] {
            std::fs::write(dir.join(p).join("kek_previous"), format!("{p}-old\n")).unwrap();
        }
        let rotating = plan(&cfg(r#""cp1""#, "cp1", extra), &layout(&dir)).unwrap();
        let apid = creds(&rotating, APID);
        assert!(apid.contains(
            "Environment=\"ANASTRO_INTEGRATIONS_PREVIOUS_KEK_FILE=%d/integrations-previous-kek\"\n"
        ));
        assert!(!apid.contains("onepassword/kek_previous"), "{apid}");
        let opd = &file(&rotating, "anastro-opd.service.d/50-anastro.conf").content;
        assert!(
            opd.contains("Environment=\"ANASTRO_OPD_PREVIOUS_KEY_FILE=%d/previous-key\"\n")
                && !opd.contains("integrations/kek_previous"),
            "{opd}"
        );
        let sdk = extra.replace("connect_url = \"https://op.example.com\"", "");
        let sdk = plan(&cfg(r#""cp1""#, "cp1", &sdk), &layout(&dir)).unwrap();
        assert!(
            sdk.services
                .iter()
                .any(|(n, u)| n == "op-sdk" && u == OP_SDK)
        );
        assert!(
            !file(&sdk, "anastro-opd.service.d/50-anastro.conf")
                .content
                .contains("CONNECT_URL")
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn auth_settings_go_to_apid() {
        let dir = std::env::temp_dir().join(format!("anastro-svc-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(dir.join("auth")).unwrap();
        std::fs::write(dir.join("auth/recovery_public_key"), "ab".repeat(32)).unwrap();
        let extra = "[auth]\napi_key_max_ttl = \"7d\"";
        let plan = plan(&cfg(r#""cp1""#, "cp1", extra), &layout(&dir)).unwrap();
        let f = file(&plan, "apid/auth.json");
        assert_eq!((f.mode, f.group), (0o640, Some("anastro")));
        let auth: crate::auth::settings::AuthFile = serde_json::from_str(&f.content).unwrap();
        assert_eq!(auth.api_key_max_secs, 7 * 86400);
        assert_eq!(auth.recovery_key, Some("ab".repeat(32)));
        // machined's endpoint and the relay admit the same key (§18.3).
        let recovery = file(&plan, RECOVERY_KEY);
        assert!(
            recovery
                .content
                .ends_with(&format!("{}\n", "ab".repeat(32)))
        );
        assert_eq!(recovery.mode, 0o644);
        assert!(
            file(&plan, "apid.env")
                .content
                .contains("ANASTRO_AUTH_CONFIG=")
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn keyd_runs_with_its_keys() {
        let dir = std::env::temp_dir().join(format!("anastro-svc-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(dir.join("postgres")).unwrap();
        for s in ["superuser", "replication", "rewind", "restapi", "anastro"] {
            std::fs::write(dir.join("postgres").join(s), "pw").unwrap();
        }
        let fs = "[storage.w]\nprovider = \"s3\"\nbucket = \"w\"\n[filesystem]\nenabled = true\nstore = \"w\"";
        let cfg = cfg(r#""cp1", "cp2", "cp3""#, "cp2", fs);
        let names =
            |plan: &Plan| -> Vec<String> { plan.services.iter().map(|(n, _)| n.clone()).collect() };
        // The lease-signing key is required with the filesystem on (apid
        // signs leases with it); without the root key, keyd doesn't run.
        std::fs::create_dir_all(dir.join("dwfs")).unwrap();
        std::fs::write(dir.join("dwfs/lease_signing_key"), "00").unwrap();
        let plan = plan(&cfg, &layout(&dir)).unwrap();
        assert!(!names(&plan).contains(&"keyd".into()));
        assert_eq!(keyd_missing(&cfg, &layout(&dir)), ["dwfs/root_key"]);
        std::fs::write(dir.join("dwfs/root_key"), "00").unwrap();
        let plan = super::plan(&cfg, &layout(&dir)).unwrap();
        assert_eq!(names(&plan), ["etcd", "postgres", "apid", "keyd", "schedd"]);
        let conf = &file(&plan, "anastro-keyd.service.d/50-anastro.conf").content;
        assert!(
            conf.contains(&format!(
                "LoadCredential=root-key:{}/dwfs/root_key\n",
                dir.display()
            )),
            "{conf}"
        );
        assert!(conf.contains("Environment=\"ANASTRO_DATABASE_PASSWORD_FILE=%d/db-password\"\n"));
        assert!(conf.contains("10.0.0.3:5432/anastro?target_session_attrs=read-write"));
        assert!(conf.contains("IPAddressAllow=10.0.0.0/24\n"));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn secretd_runs_with_the_kek() {
        let dir = std::env::temp_dir().join(format!("anastro-svc-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(dir.join("postgres")).unwrap();
        for s in ["superuser", "replication", "rewind", "restapi", "anastro"] {
            std::fs::write(dir.join("postgres").join(s), "pw").unwrap();
        }
        let cfg = cfg(r#""cp1", "cp2", "cp3""#, "cp2", "");
        let names =
            |plan: &Plan| -> Vec<String> { plan.services.iter().map(|(n, _)| n.clone()).collect() };
        // Without the KEK the store is unavailable, and apid isn't told of it.
        let plan = plan(&cfg, &layout(&dir)).unwrap();
        assert!(!names(&plan).contains(&"secretd".into()));
        assert!(!file(&plan, "apid/apid.env").content.contains("SECRETD"));
        std::fs::create_dir_all(dir.join("secrets")).unwrap();
        std::fs::write(dir.join("secrets/kek"), "00").unwrap();
        let plan = super::plan(&cfg, &layout(&dir)).unwrap();
        assert_eq!(
            names(&plan),
            ["etcd", "postgres", "apid", "secretd", "schedd"]
        );
        assert!(
            file(&plan, "apid/apid.env")
                .content
                .contains("ANASTRO_SECRETD_SOCKET=\"/run/anastro-secretd/secretd.sock\"")
        );
        let conf = &file(&plan, "anastro-secretd.service.d/50-anastro.conf").content;
        assert!(
            conf.contains(&format!(
                "LoadCredential=kek:{}/secrets/kek\n",
                dir.display()
            )),
            "{conf}"
        );
        assert!(conf.contains("Environment=\"ANASTRO_SECRETD_KEK_FILE=%d/kek\"\n"));
        assert!(!conf.contains("previous-kek"));
        assert!(conf.contains("IPAddressAllow=10.0.0.0/24\n"));
        // During a rekey it gets the KEK before too.
        std::fs::write(dir.join("secrets/kek_previous"), "00").unwrap();
        let plan = super::plan(&cfg, &layout(&dir)).unwrap();
        let conf = &file(&plan, "anastro-secretd.service.d/50-anastro.conf").content;
        assert!(
            conf.contains("Environment=\"ANASTRO_SECRETD_PREVIOUS_KEK_FILE=%d/previous-kek\"\n")
        );
        // `[secrets] store = false` turns it off.
        let mut off = cfg.clone();
        off.secrets.store = false;
        assert!(!names(&super::plan(&off, &layout(&dir)).unwrap()).contains(&"secretd".into()));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn ha_node_during_a_major_upgrade() {
        let dir = std::env::temp_dir().join(format!("anastro-svc-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(dir.join("postgres")).unwrap();
        for s in ["superuser", "replication", "rewind", "restapi", "anastro"] {
            std::fs::write(dir.join("postgres").join(s), "pw").unwrap();
        }
        let mut layout = layout(&dir);
        layout.postgres_state = dir.join("postgres.json");
        let cfg = cfg(r#""cp1", "cp2", "cp3""#, "cp2", "");
        let state = |phase: &str, active: u32, prefix: &str| {
            format!(
                r#"{{"active": {active}, "prefix": {prefix}, "upgrade": {{"from": 17, "to": 18, "phase": "{phase}",
                   "started_at": "2026-11-07T00:00:00Z", "to_prefix": "pg18-1794009600"}}}}"#
            )
        };
        let yml = |plan: &Plan, name: &str| -> serde_json::Value {
            serde_json::from_str(&file(plan, name).content).unwrap()
        };

        // Green beside blue: its own scope, data, binaries and ports.
        std::fs::write(&layout.postgres_state, state("replicating", 17, "null")).unwrap();
        let plan = plan(&cfg, &layout).unwrap();
        let names: Vec<_> = plan.services.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            ["etcd", "postgres", "postgres-other", "apid", "schedd"]
        );
        let blue = yml(&plan, "patroni/patroni.yml");
        let green = yml(&plan, "patroni-other/patroni.yml");
        assert_eq!(blue["postgresql"]["listen"], "10.0.0.2:5432");
        assert_eq!(green["scope"], "prod-pg18-1794009600");
        assert_eq!(green["postgresql"]["listen"], "10.0.0.2:5433");
        assert_eq!(green["restapi"]["listen"], "10.0.0.2:8009");
        assert_eq!(green["postgresql"]["bin_dir"], "/pg18/bin");
        assert_eq!(
            green["postgresql"]["data_dir"],
            "/var/lib/patroni/pg18-1794009600"
        );
        assert_eq!(green["postgresql"]["parameters"]["archive_mode"], "off");
        assert_eq!(
            green["postgresql"]["parameters"]["unix_socket_directories"],
            "/run/patroni-other"
        );
        assert_eq!(blue["watchdog"]["mode"], "required");
        assert_eq!(green["watchdog"]["mode"], "off");
        assert!(green["bootstrap"].get("post_bootstrap").is_none());
        assert_eq!(
            green["bootstrap"]["dcs"]["postgresql"]["parameters"]["wal_level"],
            "logical"
        );
        assert!(plan.walg_prefix.is_none());

        // Cut over: green on 5432, archiving under its prefix; blue beside it.
        std::fs::write(
            &layout.postgres_state,
            state("cut_over", 18, r#""pg18-1794009600""#),
        )
        .unwrap();
        let plan = super::plan(&cfg, &layout).unwrap();
        let green = yml(&plan, "patroni/patroni.yml");
        let blue = yml(&plan, "patroni-other/patroni.yml");
        assert_eq!(green["scope"], "prod-pg18-1794009600");
        assert_eq!(green["postgresql"]["listen"], "10.0.0.2:5432");
        assert_eq!(green["postgresql"]["parameters"]["archive_mode"], "on");
        assert_eq!(blue["scope"], "prod");
        assert_eq!(blue["postgresql"]["listen"], "10.0.0.2:5433");
        assert_eq!(blue["postgresql"]["bin_dir"], "/pg/bin");
        assert_eq!(plan.pgdata, Path::new("/var/lib/patroni/pg18-1794009600"));
        assert_eq!(plan.walg_prefix.as_deref(), Some("pg18-1794009600"));
        assert_eq!(plan.major, 18);

        // Nodes sharing a kernel's one watchdog: neither takes it.
        layout.patroni_watchdog = false;
        let plan = super::plan(&cfg, &layout).unwrap();
        assert_eq!(yml(&plan, "patroni/patroni.yml")["watchdog"]["mode"], "off");
        assert!(
            yml(&plan, "patroni/patroni.yml")["bootstrap"]
                .get("post_bootstrap")
                .is_some()
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn single_node() {
        let plan = plan(
            &cfg(r#""cp2""#, "cp2", "[postgres]\nmax_connections = 250"),
            &layout(Path::new("/nonexistent")),
        )
        .unwrap();
        assert!(!plan.ha);
        let names: Vec<_> = plan
            .services
            .iter()
            .map(|(n, u)| (n.as_str(), u.as_str()))
            .collect();
        assert_eq!(
            names,
            [("postgres", POSTGRESQL), ("apid", APID), ("schedd", SCHEDD)]
        );
        assert_eq!(
            file(&plan, "postgresql.conf").content,
            "max_connections = 250\n"
        );
        assert!(plan.patroni_url().is_none());
    }

    #[test]
    fn dwfs_lease_key_and_store() {
        let dir = std::env::temp_dir().join(format!("anastro-svc-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(dir.join("dwfs")).unwrap();
        std::fs::write(dir.join("dwfs/lease_signing_key"), "ab".repeat(32) + "\n").unwrap();
        let extra = r#"
            [storage.workspaces]
            provider = "local"
            path = "/var/lib/anastro-objects/workspaces"
            [filesystem]
            enabled = true
            store = "workspaces"
        "#;
        let plan = plan(&cfg(r#""cp2""#, "cp2", extra), &layout(&dir)).unwrap();
        assert!(
            creds(&plan, APID)
                .contains("Environment=\"ANASTRO_DWFS_LEASE_KEY_FILE=%d/dwfs-lease-key\"\n")
        );
        let env = &file(&plan, "apid.env").content;
        assert!(env.contains("ANASTRO_DWFS_LEASE_TTL=\"60s\""), "{env}");
        assert!(
            env.contains("ANASTRO_DWFS_CONFIG=\"/run/anastro/apid/dwfs.json\""),
            "{env}"
        );
        let dwfs: dwfs_control::config::DwfsConfig =
            serde_json::from_str(&file(&plan, "apid/dwfs.json").content).unwrap();
        assert_eq!(
            dwfs.store.path.as_deref(),
            Some("/var/lib/anastro-objects/workspaces")
        );
        assert!(
            file(&plan, "schedd.env")
                .content
                .contains("ANASTRO_DWFS_CONFIG=\"/run/anastro/schedd/dwfs.json\"")
        );

        // An S3 store's root credentials go to apid and schedd as theirs.
        let s3 = r#"
            [storage.workspaces]
            provider = "s3"
            bucket = "ws"
            access_key_id = "secret:storage/workspaces/access_key_id"
            secret_access_key = "secret:storage/workspaces/secret_access_key"
            sts_role_arn = "arn:aws:iam::1:role/r"
            [filesystem]
            enabled = true
            store = "workspaces"
        "#;
        std::fs::create_dir_all(dir.join("storage/workspaces")).unwrap();
        for k in ["access_key_id", "secret_access_key"] {
            std::fs::write(dir.join("storage/workspaces").join(k), format!("{k}-v\n")).unwrap();
        }
        let plan = super::plan(&cfg(r#""cp2""#, "cp2", s3), &layout(&dir)).unwrap();
        for unit in [APID, SCHEDD] {
            let conf = creds(&plan, unit);
            assert!(
                conf.contains(&format!(
                    "LoadCredential=storage.workspaces.secret_access_key:{}/storage/workspaces/secret_access_key\n",
                    dir.display()
                )),
                "{conf}"
            );
            assert!(conf.contains("Environment=\"ANASTRO_DWFS_SECRETS=%d\"\n"));
        }
        assert!(
            plan.files
                .iter()
                .all(|f| !f.path.to_string_lossy().contains("dwfs-secrets"))
        );
        // Without the secret the node can't plan its services: it's sealed.
        std::fs::remove_file(dir.join("dwfs/lease_signing_key")).unwrap();
        assert!(super::plan(&cfg(r#""cp2""#, "cp2", extra), &layout(&dir)).is_err());
        std::fs::remove_dir_all(dir).ok();
    }
    #[test]
    fn threads_run_the_agents_sidecar() {
        let plan = plan(
            &cfg(
                r#""cp2""#,
                "cp2",
                "[pidurable]\nenabled = true\n[threads]\ndefault_access = \"full\"",
            ),
            &layout(Path::new("/nonexistent")),
        )
        .unwrap();
        let names: Vec<_> = plan.services.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["postgres", "apid", "schedd", "agents"]);
        let apid = &file(&plan, "apid.env").content;
        assert!(
            apid.contains("ANASTRO_AGENTS_URL=\"http://127.0.0.1:7445\""),
            "{apid}"
        );
        assert!(
            apid.contains("ANASTRO_AGENTS_TOKEN=\"0123456789abcdef"),
            "{apid}"
        );
        assert!(
            apid.contains("ANASTRO_THREADS_DEFAULT_ACCESS=\"full\""),
            "{apid}"
        );
        let agents = file(&plan, "agents.env");
        assert_eq!(agents.group, Some("anastro-agents"));
        assert!(agents.content.contains(
            "ANASTRO_DATABASE_URL=\"postgres:///anastro?host=/run/postgresql&user=anastro\""
        ));
        assert!(agents.content.contains(&format!(
            "ANASTRO_APID_AGENTS_SOCKET=\"{AGENTS_API_SOCKET}\""
        )));
        assert!(
            agents
                .content
                .contains("ANASTRO_AGENTS_TOKEN=\"0123456789abcdef")
        );
    }
    /// A layout whose node has `gib` GiB of memory.
    fn sized(gib: u64) -> (Layout, PathBuf) {
        let dir = std::env::temp_dir().join(format!("anastro-svc-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let meminfo = dir.join("meminfo");
        std::fs::write(
            &meminfo,
            format!("MemTotal:       {} kB\nMemFree:        1 kB\n", gib << 20),
        )
        .unwrap();
        let mut l = layout(Path::new("/nonexistent"));
        l.meminfo = meminfo;
        (l, dir)
    }

    #[test]
    fn converged_node() {
        let (layout, dir) = sized(16);
        let mut c = cfg(r#""cp2""#, "cp2", "");
        let node = c.node.as_mut().unwrap();
        node.roles.push(Role::Worker);
        node.worker = Some(anastro_config::NodeWorker {
            max_cpu: Some("50%".into()),
            max_memory: Some("60%".into()),
            ..Default::default()
        });
        let plan = plan(&c, &layout).unwrap();
        assert_eq!(
            plan.services.last(),
            Some(&("hostagent".to_owned(), HOSTAGENT.to_owned()))
        );
        let max = (16u64 << 30) * 6 / 10;
        assert_eq!(
            file(&plan, "hostagent.env").content,
            format!(
                "ANASTRO_DEDICATED_WORKER=\"false\"\nANASTRO_VM_DIR_CAP=\"50%\"\nANASTRO_MAX_CPU=\"50%\"\nANASTRO_MAX_MEMORY=\"{max}\"\nANASTRO_DENY_EGRESS=\"10.0.0.0/24\"\n\
                 ANASTRO_NIX_SUBSTITUTERS=\"https://cache.nixos.org\"\n\
                 ANASTRO_NIX_TRUSTED_PUBLIC_KEYS=\"cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=\"\n\
                 ANASTRO_PACKAGE_FIREWALL=\"true\"\n"
            )
        );
        assert_eq!(
            file(&plan, "egress.env").content,
            "ANASTRO_PACKAGE_COOLDOWN=\"1d\"\nANASTRO_PACKAGE_COOLDOWN_EXEMPT=\"\"\nANASTRO_PACKAGE_FAIL_OPEN=\"false\"\n\
             ANASTRO_NPM_UPSTREAM=\"https://registry.npmjs.org/\"\nANASTRO_PYPI_UPSTREAM=\"https://pypi.org/simple/\"\n\
             ANASTRO_PYPI_FILES_UPSTREAM=\"https://files.pythonhosted.org/\"\n\
             ANASTRO_CRATES_INDEX_UPSTREAM=\"https://index.crates.io/\"\nANASTRO_CRATES_UPSTREAM=\"https://static.crates.io/\"\n\
             ANASTRO_GO_UPSTREAM=\"https://proxy.golang.org/\"\nANASTRO_RUBYGEMS_UPSTREAM=\"https://rubygems.org/\"\n\
             ANASTRO_MAVEN_UPSTREAM=\"https://repo.maven.apache.org/maven2/\"\n"
        );
        assert!(!plan.services.iter().any(|(_, u)| u == DWFSD));
        // Off, or an image without the proxy: machines go straight out.
        for (enabled, image) in [(false, true), (true, false)] {
            let mut off = c.clone();
            off.machines.package_firewall.enabled = enabled;
            let mut l = layout.clone();
            l.egress = image;
            let plan = super::plan(&off, &l).unwrap();
            assert!(
                !file(&plan, "hostagent.env")
                    .content
                    .contains("PACKAGE_FIREWALL")
            );
            assert!(!plan.services.iter().any(|(_, u)| u == EGRESS));
            assert!(!plan.files.iter().any(|f| f.path.ends_with("egress.env")));
        }
        let cpus = std::thread::available_parallelism().unwrap().get() * 50;
        assert_eq!(
            file(&plan, "workloads.slice.d/50-anastro.conf").content,
            format!("[Slice]\nCPUQuota={cpus}%\nMemoryMax={max}\n")
        );
        // The control plane keeps Postgres's quarter, and outweighs machines.
        assert_eq!(
            file(&plan, "system.slice.d/50-anastro.conf").content,
            format!(
                "[Slice]\nCPUWeight=1000\nIOWeight=1000\nMemoryMin={}\n",
                4u64 << 30
            )
        );
        assert_eq!(
            file(&plan, "postgresql.service.d/50-anastro-io.conf").content,
            "[Service]\nIOWeight=1000\n"
        );

        // With the filesystem on, machines' workspaces need the host's dwfsd,
        // up before the host agent mounts through it.
        let fs_dir = std::env::temp_dir().join(format!("anastro-svc-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(fs_dir.join("dwfs")).unwrap();
        std::fs::write(fs_dir.join("dwfs/lease_signing_key"), "00").unwrap();
        let mut fs = c.clone();
        fs.filesystem.enabled = true;
        let mut fs_layout = layout.clone();
        fs_layout.secrets_dir = fs_dir.clone();
        let plan = super::plan(&fs, &fs_layout).unwrap();
        let units: Vec<&str> = plan.services.iter().map(|(_, u)| u.as_str()).collect();
        assert_eq!(units[units.len() - 3..], [EGRESS, DWFSD, HOSTAGENT]);
        std::fs::remove_dir_all(fs_dir).ok();

        // 60% and Postgres's 25% leave less than 2 GiB of 8.
        let (small, small_dir) = sized(8);
        let e = format!("{:#}", super::plan(&c, &small).unwrap_err());
        assert!(e.contains("must leave 2 GiB for the OS"), "{e}");
        // Unset, machines get what's left.
        c.node.as_mut().unwrap().worker.as_mut().unwrap().max_memory = None;
        let plan = super::plan(&c, &small).unwrap();
        assert!(
            file(&plan, "hostagent.env")
                .content
                .contains(&format!("ANASTRO_MAX_MEMORY=\"{}\"", 4u64 << 30))
        );
        c.postgres.memory = "7G".into();
        let e = format!("{:#}", super::plan(&c, &small).unwrap_err());
        assert!(e.contains("leave machines nothing"), "{e}");

        c.postgres.memory = "auto".into();
        c.node.as_mut().unwrap().worker.as_mut().unwrap().max_cpu = Some("lots".into());
        let e = format!("{:#}", super::plan(&c, &layout).unwrap_err());
        assert!(e.contains("max_cpu"), "{e}");
        std::fs::remove_dir_all(dir).ok();
        std::fs::remove_dir_all(small_dir).ok();
    }

    #[test]
    fn worker_only_node() {
        let (layout, dir) = sized(16);
        let mut c = cfg(
            r#""cp1", "cp2", "cp3""#,
            "w1",
            "[iroh]\nrun_relay = true\n[storage.w]\nprovider = \"s3\"\nbucket = \"w\"\n[filesystem]\nenabled = true\nstore = \"w\"",
        );
        let node = c.node.as_mut().unwrap();
        node.roles = vec![Role::Worker];
        node.worker = Some(anastro_config::NodeWorker {
            vm_disk: Some("/dev/vdb".into()),
            ..Default::default()
        });
        // No secrets at all: a worker needs none of the cluster's.
        let plan = plan(&c, &layout).unwrap();
        assert!(!plan.ha);
        let names: Vec<_> = plan.services.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["egress", "dwfsd", "hostagent"]);
        assert!(plan.firewall.is_none());
        assert!(plan.patroni_url().is_none());
        let mut nix = c.clone();
        nix.machines.nix.substituters = vec!["https://a.example.com".into(), "https://b".into()];
        let env = file(&super::plan(&nix, &layout).unwrap(), "hostagent.env")
            .content
            .clone();
        assert!(
            env.starts_with(&format!(
                "ANASTRO_DEDICATED_WORKER=\"true\"\nANASTRO_VM_DISK=\"/dev/vdb\"\nANASTRO_MAX_MEMORY=\"{}\"\nANASTRO_DENY_EGRESS=\"10.0.0.0/24\"\n",
                14u64 << 30
            )),
            "{env}"
        );
        assert!(
            env.contains("ANASTRO_NIX_SUBSTITUTERS=\"https://a.example.com https://b\"\n"),
            "{env}"
        );
        assert!(plan.files.iter().all(|f| !f.path.ends_with("apid.env")
            && !f.path.starts_with("/run/systemd/system/system.slice.d")));
        let mut without_dwfsd = layout.clone();
        without_dwfsd.dwfsd = false;
        let plan = super::plan(&c, &without_dwfsd).unwrap();
        assert_eq!(plan.services.len(), 2);

        c.node.as_mut().unwrap().roles.clear();
        let e = format!("{:#}", super::plan(&c, &layout).unwrap_err());
        assert!(e.contains("none of"), "{e}");
        std::fs::remove_dir_all(dir).ok();
    }

    /// The secrets a `garage` store's storage node gets.
    fn garage_secrets() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("anastro-svc-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(dir.join("storage/w")).unwrap();
        std::fs::create_dir_all(dir.join("postgres")).unwrap();
        std::fs::write(dir.join("postgres/anastro"), "db-password").unwrap();
        for name in [
            "gateway_key",
            "garage_access_key_id",
            "garage_secret_access_key",
            "garage_rpc_secret",
            "garage_admin_token",
            "garage_credential_generation",
        ] {
            std::fs::write(dir.join("storage/w").join(name), name).unwrap();
        }
        dir
    }

    const GARAGE_STORE: &str = "[storage.w]\nprovider = \"garage\"\nreplication = 2\norg_quota_bytes = 1234\n[filesystem]\nenabled = true\nstore = \"w\"\n\
        [storage_nodes.s1]\naddress = \"10.0.0.2\"\nzone = \"rack-a\"\n\
        [storage_nodes.s2]\naddress = \"10.0.0.7\"\nzone = \"rack-b\"";

    #[test]
    fn storage_only_node_runs_garage_and_its_gateway() {
        let secrets = garage_secrets();
        let layout = layout(&secrets);
        let mut c = cfg(r#""cp1", "cp2", "cp3""#, "s1", GARAGE_STORE);
        let node = c.node.as_mut().unwrap();
        node.roles = vec![Role::Storage];
        node.storage.objects_disk = Some("/dev/vdc".into());
        node.storage.zone = Some("rack-a".into());
        let plan = plan(&c, &layout).unwrap();
        let names: Vec<_> = plan.services.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["garage", "objects"]);
        let garage = &file(&plan, "garage.toml").content;
        assert!(garage.contains("replication_factor = 2\n"), "{garage}");
        assert!(
            garage.contains("rpc_public_addr = \"10.0.0.2:3901\"\n"),
            "{garage}"
        );
        assert!(
            garage.contains("api_bind_addr = \"127.0.0.1:3900\"\n"),
            "{garage}"
        );
        assert!(
            garage.contains("api_bind_addr = \"127.0.0.1:3903\"\n"),
            "{garage}"
        );
        assert!(!garage.contains("[::]:3903"), "{garage}");
        assert!(
            garage.contains(
                "rpc_secret_file = \"/run/credentials/anastro-garage.service/rpc-secret\""
            ),
            "{garage}"
        );
        let garage_creds = &plan
            .files
            .iter()
            .find(|f| {
                f.path
                    .ends_with("anastro-garage.service.d/50-anastro-credentials.conf")
            })
            .unwrap()
            .content;
        assert!(
            garage_creds.contains(
                "Environment=\"ANASTRO_GARAGE_CREDENTIAL_GENERATION=%d/credential-generation\""
            ),
            "{garage_creds}"
        );
        // No secret in a rendered file but the credentials drop-ins.
        for f in &plan.files {
            if !f.content.starts_with(CREDENTIALS_HEADER) {
                assert!(
                    !f.content.contains("garage_rpc_secret"),
                    "{}",
                    f.path.display()
                );
            }
        }
        let env = &file(&plan, "objects.env").content;
        for line in [
            "ANASTRO_OBJECTS_STORE=\"w\"",
            "ANASTRO_OBJECTS_ZONE=\"rack-a\"",
            "ANASTRO_OBJECTS_DISK=\"/dev/vdc\"",
            "ANASTRO_OBJECTS_NODES=\"/run/anastro/objects-nodes\"",
            "ANASTRO_OBJECTS_ORG_QUOTA_BYTES=\"1234\"",
            "ANASTRO_OBJECTS_STORAGE_NODES=\"/run/anastro/storage-nodes\"",
            "ANASTRO_OBJECTS_ADMIN_SOCKET=\"/run/anastro-objects/admin.sock\"",
            "ANASTRO_OBJECTS_ADMIN_DIAL_SOCKET=\"/run/anastro/garage-admin-dial.sock\"",
        ] {
            assert!(env.contains(line), "{line}: {env}");
        }
        let creds = &plan
            .files
            .iter()
            .find(|f| {
                f.path
                    .ends_with("anastro-objects.service.d/50-anastro-credentials.conf")
            })
            .unwrap()
            .content;
        assert!(
            creds.contains("LoadCredential=storage.w.gateway_key:"),
            "{creds}"
        );
        assert!(
            creds.contains("LoadCredential=storage.w.garage_admin_token:"),
            "{creds}"
        );
        assert!(
            creds.contains("LoadCredential=storage.w.garage_credential_generation:"),
            "{creds}"
        );
        assert!(creds.contains("LoadCredential=db-password:"), "{creds}");
        assert!(
            creds.contains("ANASTRO_DATABASE_URL=postgres://anastro@10.0.0.1:5432,10.0.0.2:5432,10.0.0.3:5432/anastro?target_session_attrs=read-write&sslmode=require"),
            "{creds}"
        );
        assert!(creds.contains("IPAddressAllow=10.0.0.0/24"), "{creds}");
        assert!(!creds.contains("garage_rpc_secret"), "{creds}");
        assert!(creds.contains("LoadCredential=db-password:"), "{creds}");
        assert!(
            creds.contains("ANASTRO_DATABASE_PASSWORD_FILE=%d/db-password"),
            "{creds}"
        );
        assert!(
            creds.contains("ANASTRO_DATABASE_URL=postgres://anastro@10.0.0.1:5432,10.0.0.2:5432,10.0.0.3:5432/anastro?target_session_attrs=read-write&sslmode=require"),
            "{creds}"
        );
        assert!(creds.contains("IPAddressAllow=10.0.0.0/24"), "{creds}");
        let fw = plan.firewall.as_deref().unwrap();
        assert!(
            fw.contains("ip saddr 10.0.0.0/24 tcp dport { 3901 }"),
            "{fw}"
        );
        assert!(!fw.contains("3903"), "{fw}");

        // Without a garage store, a storage node runs nothing.
        let mut s3 = cfg(
            r#""cp1", "cp2", "cp3""#,
            "s1",
            "[storage.w]\nprovider = \"s3\"\nbucket = \"w\"",
        );
        s3.node.as_mut().unwrap().roles = vec![Role::Storage];
        let plan = super::plan(&s3, &layout).unwrap();
        assert!(plan.services.is_empty());
        std::fs::remove_dir_all(secrets).ok();
    }

    #[test]
    fn converged_storage_opens_garage_ports_beside_the_control_planes() {
        let secrets = garage_secrets();
        std::fs::create_dir_all(secrets.join("dwfs")).unwrap();
        std::fs::write(secrets.join("dwfs/lease_signing_key"), "k").unwrap();
        let layout = layout(&secrets);
        let mut c = cfg(r#""cp2""#, "cp2", GARAGE_STORE);
        c.node.as_mut().unwrap().roles.push(Role::Storage);
        let plan = plan(&c, &layout).unwrap();
        let names: Vec<_> = plan.services.iter().map(|(n, _)| n.as_str()).collect();
        assert!(names.ends_with(&["garage", "objects"]), "{names:?}");
        let fw = plan.firewall.as_deref().unwrap();
        assert!(fw.contains(&format!("{PRIVATE_PORTS}, 3901")), "{fw}");
        assert!(!fw.contains("3903"), "{fw}");
        std::fs::remove_dir_all(secrets).ok();
    }

    #[test]
    fn single_postgres_rejects_a_remote_storage_gateway() {
        let secrets = garage_secrets();
        std::fs::create_dir_all(secrets.join("dwfs")).unwrap();
        std::fs::write(secrets.join("dwfs/lease_signing_key"), "k").unwrap();
        let layout = layout(&secrets);

        let control = cfg(r#""cp1""#, "cp1", GARAGE_STORE);
        let control_plan = plan(&control, &layout).unwrap();
        assert!(
            file(&control_plan, "postgresql.conf")
                .content
                .contains("listen_addresses = '127.0.0.1,10.0.0.2'")
        );
        assert_eq!(
            file(&control_plan, "postgresql-objects-hba.conf").content,
            "host anastro anastro 10.0.0.0/24 scram-sha-256\n"
        );
        assert!(
            creds(&control_plan, POSTGRESQL).contains("LoadCredential=objects-db-password:"),
            "{}",
            creds(&control_plan, POSTGRESQL)
        );

        let mut storage = cfg(r#""cp1""#, "s1", GARAGE_STORE);
        storage.node.as_mut().unwrap().roles = vec![Role::Storage];
        let error = plan(&storage, &layout).unwrap_err();
        assert_eq!(
            error.to_string(),
            "a storage-only node needs postgres.mode = \"ha\" for quota accounting"
        );
        std::fs::remove_dir_all(secrets).ok();
    }

    #[test]
    fn cold_start_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            readiness_failure_at(&dir.path().join("missing"), Duration::from_secs(30)),
            Some("readiness-starting".into())
        );
    }

    #[test]
    fn delayed_garage_recovery_needs_two_successes() {
        let mut tracker = ReadinessTracker::default();
        assert_eq!(
            tracker.record(Some("garage-starting")).reason,
            "garage-starting"
        );
        let first = tracker.record(None);
        assert!(!first.ready);
        assert_eq!(first.reason, "warming-up");
        assert!(tracker.record(None).ready);
    }

    #[test]
    fn bad_credentials_postgres_failure_and_timeout_clear_readiness() {
        let mut tracker = ReadinessTracker::default();
        tracker.record(None);
        assert!(tracker.record(None).ready);
        for reason in [
            "garage-credentials",
            "postgres-availability",
            "garage-probe-timeout",
        ] {
            let report = tracker.record(Some(reason));
            assert!(!report.ready);
            assert_eq!(report.reason, reason);
            tracker.record(None);
            assert!(tracker.record(None).ready);
        }
    }

    #[test]
    fn stale_report_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("readiness.json");
        let report = ReadinessReport {
            version: 1,
            ready: true,
            reason: "ok".into(),
            checked_at: time::OffsetDateTime::now_utc().unix_timestamp() - 31,
        };
        write_readiness(&path, &report).unwrap();
        assert_eq!(
            readiness_failure_at(&path, Duration::from_secs(30)),
            Some("readiness-stale".into())
        );
    }

    #[test]
    fn concurrent_readers_only_see_complete_reports() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("readiness.json");
        let report = ReadinessTracker::default().record(Some("garage-starting"));
        write_readiness(&path, &report).unwrap();
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    for _ in 0..100 {
                        assert_eq!(
                            readiness_failure_at(&path, Duration::from_secs(30)),
                            Some("garage-starting".into())
                        );
                    }
                });
            }
        });
    }
}
