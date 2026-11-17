//! `anastrod hostagent`: runs machines on a worker or converged node (§2.3,
//! §14). It has its own iroh identity, registers with `apid` over
//! `anastro/agent/1` with the proof `machined` signs for it, and converges on
//! the desired set each heartbeat returns: one Cloud Hypervisor microVM per
//! machine, in `workloads.slice`, with its own disk, tap and `virtiofsd`. It
//! serves `anastro/host/1` (exec, terminals, signals, checkpoints) to the
//! control plane. The host's `dwfsd` mounts each machine's workspace for it
//! ([`dwfsd`]) and reaches the control plane through it ([`upstream`]).
//!
//! Linux runs Cloud Hypervisor; dedicated Apple Silicon Macs run Tart with
//! a DWFS runner inside each VM. Runtime tests use stand-ins for both.

pub mod agent;
pub mod ch;
pub mod devices;
pub mod dwfsd;
pub mod envs;
pub mod gateway;
pub mod guest;
pub mod hardware;
pub mod hooks;
pub mod host_api;
pub mod inventory;
pub mod mac_peer;
pub mod mac_upstream;
pub mod migrate;
pub mod net;
pub mod proof;
pub mod scrub;
pub mod secrets;
#[cfg(target_os = "linux")]
pub mod storage;
pub mod supervise;
pub mod tart;
pub mod upstream;
pub mod vm;
mod workspace_file;

use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;

use anyhow::{Context, bail};
use tokio::process::Command;

pub use proof::{ControlPlaneNode, NodeProof};

/// Where `machined` reads the host agent's endpoint ID, and writes its proof.
pub const STATE_DIR: &str = "/var/lib/anastro-hostagent";
pub const PROOF: &str = "/run/anastro/hostagent/proof.json";
/// The host agent's iroh port (UDP), beside `machined`'s 7444 (§11.1).
pub const IROH_PORT: u16 = 7445;

#[derive(Debug, Clone, clap::Args)]
pub struct Args {
    /// Enable Tart on a dedicated Apple Silicon Mac, cloning this image.
    #[arg(long, env = "ANASTRO_TART_IMAGE", requires_all = ["tart_identity", "tart_known_hosts"])]
    pub tart_image: Option<String>,
    #[arg(long, env = "ANASTRO_TART", default_value = "tart")]
    pub tart: String,
    #[arg(long, env = "ANASTRO_TART_IDENTITY")]
    pub tart_identity: Option<PathBuf>,
    #[arg(long, env = "ANASTRO_TART_KNOWN_HOSTS")]
    pub tart_known_hosts: Option<PathBuf>,
    /// Apple's macOS virtualization limit, further bounded by CPU/memory.
    #[arg(long, env = "ANASTRO_TART_MAX_VMS", default_value_t = 2)]
    pub tart_max_vms: usize,
    /// On a Mac without machined: its pinned node key and registration data.
    #[arg(long, requires_all = ["node_name", "control_plane_file"])]
    pub node_key: Option<PathBuf>,
    #[arg(long)]
    pub node_name: Option<String>,
    /// JSON array of ControlPlaneNode with endpoint IDs and address hints.
    #[arg(long)]
    pub control_plane_file: Option<PathBuf>,
    /// Custom capabilities offered by this worker.
    #[arg(
        long = "capability",
        env = "ANASTRO_HOST_CAPABILITIES",
        value_delimiter = ','
    )]
    pub capabilities: Vec<String>,
    /// Exclusive gpu:<name>=<PCI sysfs path> or usb:<name>=<PCI sysfs path>.
    #[arg(long = "device", env = "ANASTRO_HOST_DEVICES", value_delimiter = ',')]
    pub devices: Vec<String>,
    #[arg(long, env = "ANASTRO_DEDICATED_WORKER", default_value_t = false, action = clap::ArgAction::Set)]
    pub dedicated_worker: bool,
    /// The host agent's own iroh key (`iroh.key`) and endpoint ID (`iroh.id`,
    /// which `machined` signs).
    #[arg(long, env = "ANASTRO_HOSTAGENT_STATE", default_value = STATE_DIR)]
    pub state_dir: PathBuf,

    /// The node's proof for this host agent, written by `machined`.
    #[arg(long, env = "ANASTRO_HOSTAGENT_PROOF", default_value = PROOF)]
    pub proof: PathBuf,

    /// `machined`'s hardware report for the node, passed on in heartbeats
    /// (§2.4). Missing (a Mac, no `machined`): the agent collects its own.
    #[arg(long, env = "ANASTRO_HARDWARE_REPORT", default_value = anastro_hardware::REPORT)]
    pub hardware_report: PathBuf,

    /// Where the agent asks `machined` for a benchmark.
    #[arg(long, env = "ANASTRO_HARDWARE_REQUEST", default_value = anastro_hardware::ROOT_REQUEST)]
    pub hardware_request: PathBuf,

    /// iroh endpoint address (UDP) for `anastro/host/1`.
    #[arg(
        long,
        env = "ANASTRO_HOSTAGENT_IROH_LISTEN",
        default_value = "0.0.0.0:7445"
    )]
    pub iroh_listen: SocketAddr,

    /// Machines' disks, records and sockets.
    #[arg(long, env = "ANASTRO_VM_DIR", default_value = "/var/lib/anastro-vms")]
    pub vm_dir: PathBuf,

    /// `node.worker.vm_disk`: formatted if blank, mounted at `--vm-dir`.
    #[arg(long, env = "ANASTRO_VM_DISK")]
    pub vm_disk: Option<PathBuf>,

    /// Without `--vm-disk`: cap the machines' space on the node's own disk with
    /// a filesystem image of this size (`200G`, or `50%` of that disk), made
    /// once and mounted at `--vm-dir`.
    #[arg(long, env = "ANASTRO_VM_DIR_CAP")]
    pub vm_dir_cap: Option<String>,

    /// Each machine's workspace is `<dir>/<machine id>`, shared into it with
    /// virtio-fs; `dwfsd` mounts workspaces there (§13.15). Default:
    /// `<vm-dir>/workspaces`.
    #[arg(long, env = "ANASTRO_WORKSPACES")]
    pub workspaces: Option<PathBuf>,

    /// The host's `dwfsd`, which mounts machines' workspaces (§13.15).
    #[arg(
        long,
        env = "ANASTRO_DWFSD_SOCKET",
        default_value = anastro_agent_proto::dwfsd::SOCKET
    )]
    pub dwfsd_socket: PathBuf,

    /// Where `dwfsd` reaches the control plane through this host agent
    /// (root only).
    #[arg(
        long,
        env = "ANASTRO_HOSTAGENT_UPSTREAM",
        default_value = anastro_agent_proto::dwfsd::UPSTREAM_SOCKET
    )]
    pub upstream_socket: PathBuf,

    /// The base guest image (a directory with `kernel`, `rootfs`, and
    /// optionally `initrd` and `cmdline`). Without it, no machine can start.
    #[arg(long, env = "ANASTRO_GUEST_IMAGE")]
    pub guest_image: Option<PathBuf>,

    /// `nix`, to fetch machines' Nix environments into a store on `--vm-dir`
    /// (§14.2). Without it, only the base image boots.
    #[arg(long, env = "ANASTRO_NIX")]
    pub nix: Option<PathBuf>,

    /// `[machines.nix] substituters`: where Nix environments come from.
    #[arg(long, env = "ANASTRO_NIX_SUBSTITUTERS", value_delimiter = ' ')]
    pub nix_substituters: Vec<String>,

    /// `[machines.nix] trusted_public_keys`: who signs them.
    #[arg(long, env = "ANASTRO_NIX_TRUSTED_PUBLIC_KEYS", value_delimiter = ' ')]
    pub nix_trusted_public_keys: Vec<String>,

    #[arg(
        long,
        env = "ANASTRO_CLOUD_HYPERVISOR",
        default_value = "cloud-hypervisor"
    )]
    pub cloud_hypervisor: String,

    #[arg(long, env = "ANASTRO_VIRTIOFSD", default_value = "virtiofsd")]
    pub virtiofsd: String,

    /// `node.worker.taints`: what a machine must tolerate to run here.
    #[arg(long = "taint", env = "ANASTRO_HOST_TAINTS", value_delimiter = ',')]
    pub taints: Vec<String>,

    /// `virtiofsd --sandbox`.
    #[arg(long, env = "ANASTRO_VIRTIOFSD_SANDBOX", default_value = "namespace")]
    pub virtiofsd_sandbox: String,

    /// Run `cloud-hypervisor` as this user (in group `kvm`) rather than root.
    #[arg(long, env = "ANASTRO_VM_USER")]
    pub vm_user: Option<String>,

    /// `systemd`: each VM a transient unit in `--slice`. `detached`: plain
    /// processes (containers without systemd).
    #[arg(long, env = "ANASTRO_HOSTAGENT_SUPERVISOR", default_value = "systemd")]
    pub supervisor: String,

    #[arg(
        long,
        env = "ANASTRO_WORKLOADS_SLICE",
        default_value = "workloads.slice"
    )]
    pub slice: String,

    /// The machines' addresses; the host has the first.
    #[arg(long, env = "ANASTRO_MACHINE_NETWORK", default_value = "10.213.0.0/16")]
    pub machine_network: net::Cidr,

    #[arg(long, env = "ANASTRO_MACHINE_BRIDGE", default_value = "anbr0")]
    pub bridge: String,

    /// DNS servers machines are given.
    #[arg(
        long,
        env = "ANASTRO_MACHINE_DNS",
        value_delimiter = ',',
        default_value = "1.1.1.1,9.9.9.9"
    )]
    pub dns: Vec<Ipv4Addr>,

    /// More destinations machines may never reach, besides private and
    /// link-local ranges (e.g. `network.private.cidr`).
    #[arg(long, env = "ANASTRO_DENY_EGRESS", value_delimiter = ',')]
    pub deny_egress: Vec<String>,

    /// Give machines no network at all.
    #[arg(long)]
    pub no_network: bool,

    /// `[machines.package_firewall] enabled`: machines' web connections go
    /// through the egress proxy (`anastrod egress`), which checks the package
    /// registries'. Linux only.
    #[arg(long, env = "ANASTRO_PACKAGE_FIREWALL", default_value_t = false, action = clap::ArgAction::Set)]
    pub package_firewall: bool,

    /// `[machines.package_firewall] allow_machine_opt_out`: a machine whose
    /// env sets `ANASTRO_PACKAGE_FIREWALL=off` is passed through unchecked.
    #[arg(long, env = "ANASTRO_PACKAGE_FIREWALL_OPT_OUT", default_value_t = false, action = clap::ArgAction::Set)]
    pub package_firewall_opt_out: bool,

    /// Where the egress proxy listens, on the host's address on the bridge.
    #[arg(long, env = "ANASTRO_EGRESS_PORT", default_value_t = anastro_egress::PORT)]
    pub egress_port: u16,

    /// `node.worker.max_cpu`: a share (`50%`) or a count.
    #[arg(long, env = "ANASTRO_MAX_CPU")]
    pub max_cpu: Option<String>,

    /// `node.worker.max_memory`: a share (`60%`) or an amount (`64G`).
    #[arg(long, env = "ANASTRO_MAX_MEMORY")]
    pub max_memory: Option<String>,
}

pub async fn run(args: Args) -> anyhow::Result<()> {
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = args;
        bail!("the host agent supports Linux/KVM and macOS/Tart");
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    runtime::run(args).await
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod runtime {
    use std::collections::HashSet;
    use std::net::IpAddr;
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Duration;

    use anastro_agent_proto::{HOST_ALPN, Inventory};
    use anastro_iroh_transport::{self as iroh, Enrolled, Handler};
    use tokio::sync::watch;

    use super::*;
    use crate::supervise::Supervisor;
    use crate::vm::{GuestImage, Manager, Settings};

    pub async fn run(args: Args) -> anyhow::Result<()> {
        #[cfg(target_os = "linux")]
        {
            anyhow::ensure!(
                args.tart_image.is_none(),
                "Tart requires an Apple Silicon Mac"
            );
            inventory::check_kvm()?;
        }
        #[cfg(target_os = "macos")]
        {
            anyhow::ensure!(
                std::env::consts::ARCH == "aarch64",
                "Tart requires Apple Silicon"
            );
            anyhow::ensure!(
                args.tart_image.is_some() && args.dedicated_worker,
                "macOS needs --tart-image and --dedicated-worker true"
            );
            anyhow::ensure!(
                args.vm_disk.is_none()
                    && args.vm_dir_cap.is_none()
                    && args.vm_user.is_none()
                    && !args.no_network,
                "Tart does not support Linux VM disks/caps, vm-user or --no-network; SSH requires its isolated network"
            );
            std::fs::create_dir_all(&args.vm_dir)?;
        }
        let devices = crate::devices::Devices::load(&args.devices, args.dedicated_worker)?;
        anyhow::ensure!(
            !args
                .capabilities
                .iter()
                .any(|c| crate::devices::exclusive(c)),
            "GPU/USB capabilities must be declared with --device"
        );
        anyhow::ensure!(
            args.tart_image.is_none() || (1..=2).contains(&args.tart_max_vms),
            "Tart supports one or two macOS VMs per worker"
        );
        let key = iroh::load_or_create_key(&args.state_dir.join("iroh.key"))?;
        iroh::write_atomic(
            &args.state_dir.join("iroh.id"),
            format!("{}\n", key.public()).as_bytes(),
            0o644,
        )
        .context("writing the endpoint ID")?;
        tracing::info!(endpoint_id = %key.public(), "host agent identity");

        let guest = match &args.guest_image {
            Some(dir) => match GuestImage::load(dir) {
                Ok(g) => Some(g),
                Err(e) => {
                    tracing::error!(
                        error = format!("{e:#}"),
                        "no usable guest image: machines can't start"
                    );
                    None
                }
            },
            None => {
                tracing::warn!("no --guest-image: machines can't start");
                None
            }
        };
        let mut deny: Vec<String> = net::DEFAULT_DENY.iter().map(|s| (*s).to_owned()).collect();
        deny.extend(args.deny_egress.iter().filter(|d| !d.is_empty()).cloned());
        let network = (!args.no_network && args.tart_image.is_none()).then(|| net::Network {
            bridge: args.bridge.clone(),
            cidr: args.machine_network,
            dns: args.dns.clone(),
            deny: deny.clone(),
            tap_user: args.vm_user.clone(),
            egress: args.package_firewall.then(|| net::Egress {
                port: args.egress_port,
                machines: args.state_dir.join("egress.json"),
                opt_out: args.package_firewall_opt_out,
            }),
        });
        let capacity = inventory::capacity(
            &args.vm_dir,
            args.max_cpu.as_deref(),
            args.max_memory.as_deref(),
        )
        .await?;
        let supervisor = match if args.tart_image.is_some() {
            "detached"
        } else {
            args.supervisor.as_str()
        } {
            "systemd" => Supervisor::Systemd {
                slice: args.slice.clone(),
            },
            "detached" => Supervisor::Detached {
                dir: args.vm_dir.join("run"),
            },
            other => bail!("--supervisor {other}: systemd or detached"),
        };
        let nix = args.nix.as_ref().map(|nix| {
            Arc::new(crate::envs::NixEnvs::new(
                nix.clone(),
                args.vm_dir.clone(),
                args.nix_substituters.clone(),
                args.nix_trusted_public_keys.clone(),
            ))
        });
        let mut environments: Vec<String> = guest
            .iter()
            .map(|_| "base".to_owned())
            .chain(nix.iter().flat_map(|n| n.cached()))
            .collect();
        if args.tart_image.is_some() {
            environments = vec!["macos".into()];
        }
        let tart = args.tart_image.as_ref().map(|image| crate::tart::Tart {
            binary: args.tart.clone(),
            home: args.vm_dir.join("tart"),
            image: image.clone(),
            ssh: "/usr/bin/ssh".into(),
            identity: args
                .tart_identity
                .clone()
                .expect("required with tart-image"),
            known_hosts: args
                .tart_known_hosts
                .clone()
                .expect("required with tart-image"),
            upstream: args.upstream_socket.clone(),
            deny,
            max_vms: args.tart_max_vms.min(2),
        });
        let manager = Manager::open(
            Settings {
                tart,
                devices: devices.clone(),
                workspaces: args
                    .workspaces
                    .clone()
                    .unwrap_or_else(|| args.vm_dir.join("workspaces")),
                dwfsd: Some(crate::dwfsd::Dwfsd::new(&args.dwfsd_socket)),
                vm_dir: args.vm_dir.clone(),
                guest: guest.clone(),
                nix,
                cloud_hypervisor: if args.tart_image.is_some() {
                    String::new()
                } else {
                    executable(&args.cloud_hypervisor)?
                },
                virtiofsd: if args.tart_image.is_some() {
                    String::new()
                } else {
                    executable(&args.virtiofsd)?
                },
                virtiofsd_sandbox: args.virtiofsd_sandbox.clone(),
                vm_user: args.vm_user.clone(),
                net: network,
                capacity,
            },
            supervisor,
        )
        .await?;
        // Machines stay as their records say while the control plane is away.
        tokio::spawn({
            let manager = manager.clone();
            async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(10)).await;
                    manager.refresh();
                }
            }
        });

        if let Some(path) = &args.node_key {
            let node_key = iroh::load_or_create_key(path)?;
            let nodes: Vec<ControlPlaneNode> = serde_json::from_slice(&std::fs::read(
                args.control_plane_file.as_ref().expect("required"),
            )?)?;
            anyhow::ensure!(
                !nodes.is_empty(),
                "control-plane-file must name at least one control-plane node"
            );
            let proof = NodeProof::sign(
                &node_key,
                args.node_name.as_deref().expect("required"),
                key.public(),
                nodes,
                None,
            );
            iroh::write_atomic(&args.proof, &serde_json::to_vec_pretty(&proof)?, 0o600)?;
        }
        // The proof names the relay and the control plane to let in.
        let proof = loop {
            match NodeProof::read(&args.proof) {
                Ok(Some(p)) if p.verify(key.public()).is_ok() => break p,
                Ok(_) => {}
                Err(e) => tracing::warn!(error = format!("{e:#}"), "node proof"),
            }
            tracing::info!(path = %args.proof.display(), "waiting for machined's proof for this host agent");
            tokio::time::sleep(Duration::from_secs(2)).await;
        };
        let initial: HashSet<_> = proof
            .control_plane
            .iter()
            .filter_map(|c| c.endpoint_id.parse().ok())
            .collect();
        let (trusted, trusted_rx) = watch::channel(Arc::new(initial));
        let enrolled = Enrolled::from_receiver(trusted_rx);
        // The node's relay, then the control plane's: each lets this host
        // agent in by its node's proof until it has registered (§11.4).
        let mut relays: Vec<iroh::RelayUrl> = Vec::new();
        for url in proof.relay_url.iter().chain(
            proof
                .control_plane
                .iter()
                .filter_map(|c| c.relay_url.as_ref()),
        ) {
            let url = url.parse().with_context(|| format!("relay {url:?}"))?;
            if !relays.contains(&url) {
                relays.push(url);
            }
        }
        let home = relays.first().map(ToString::to_string);
        let endpoint = iroh::bind_vouched(
            key.clone(),
            &iroh::Options {
                listen: Some(args.iroh_listen),
                relays,
                enrolled: Some(enrolled.clone()),
                objects: None,
            },
            anastro_agent_proto::relay_token(&proof.node_endpoint, &proof.node_proof),
        )
        .await
        .context("binding iroh endpoint")?;
        let mut handlers = vec![
            (
                HOST_ALPN,
                Handler::Router(host_api::router(manager.clone())),
            ),
            (
                anastro_agent_proto::MIGRATE_ALPN,
                Handler::Router(migrate::router(manager.clone())),
            ),
        ];
        if args.tart_image.is_some() {
            handlers.push((
                iroh::PEER_ALPN,
                Handler::Router(crate::mac_peer::router(manager.clone())),
            ));
        } else {
            handlers.push((
                iroh::PEER_ALPN,
                Handler::Forward(args.dwfsd_socket.with_extension("peer.sock")),
            ));
        }
        let router = iroh::serve(endpoint.clone(), handlers, Some(enrolled));
        manager.set_dialer(Arc::new(migrate::Iroh(endpoint.clone())));
        tracing::info!(addr = %args.iroh_listen, "host agent serving anastro/host/1 and anastro/migrate/1");
        serve_upstream(
            &args.upstream_socket,
            upstream::Upstream::new(endpoint.clone(), args.proof.clone()),
        )?;
        manager.adopt_mounts().await;

        let cpuinfo = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
        let arch = std::env::consts::ARCH;
        let hardware = hardware::Hardware::start(&args).await;
        let inventory = Inventory {
            max_machines: args
                .tart_image
                .as_ref()
                .map(|_| args.tart_max_vms.min(2) as u32),
            capabilities: [
                vec![
                    if args.tart_image.is_some() {
                        "macos".into()
                    } else {
                        "linux".into()
                    },
                    format!("arch:{arch}"),
                ],
                args.capabilities.clone(),
                devices.capabilities(),
                hardware.capabilities.clone(),
            ]
            .concat(),
            arch: arch.into(),
            cpus: capacity.cpus,
            memory_bytes: capacity.memory_bytes,
            disk_bytes: capacity.disk_bytes,
            migration_group: inventory::migration_group(arch, &cpuinfo),
            hypervisor: if args.tart_image.is_some() {
                format!("tart {}", inventory::hypervisor(&args.tart).await?)
            } else {
                inventory::hypervisor(&args.cloud_hypervisor).await?
            },
            // The relay too: a host behind NAT is dialed through it.
            addrs: addrs(&endpoint, args.iroh_listen.port(), args.machine_network)
                .await
                .into_iter()
                .chain(home)
                .collect(),
            environments,
        };
        tracing::info!(?inventory, "inventory");
        // §19: git credentials and secrets, through the agent's session.
        let link = Arc::new(secrets::ControlLink::default());
        let delivery = secrets::Delivery::new(link.clone(), manager.settings().workspaces.clone());
        manager.set_secrets(delivery.clone());
        let owner = args
            .vm_user
            .as_deref()
            .map(crate::vm::user_ids)
            .transpose()?;
        tokio::spawn(secrets::serve_host_ports(manager.clone(), delivery, owner));
        let machines = manager.clone();
        // A first benchmark before taking machines (§2.4).
        hardware.enroll().await;
        let agent = agent::Agent {
            hardware,
            endpoint,
            proof_path: args.proof.clone(),
            inventory,
            taints: args.taints.clone(),
            manager,
            trusted,
            link,
        };
        tokio::select! {
            _ = agent.run() => {}
            () = shutdown_signal() => {}
        }
        // The machines keep running: the next host agent adopts them. Unless
        // the host is going down, when they're saved, to restore once it's
        // back (§9.6).
        if system_stopping().await {
            machines.save_all().await;
        }
        router.shutdown().await.ok();
        Ok(())
    }

    /// launchd uses the same termination signal for unloads and shutdowns.
    /// Checkpoint Mac VMs on either; a crashed agent still adopts live VMs.
    #[cfg(target_os = "macos")]
    async fn system_stopping() -> bool {
        true
    }

    /// The system is rebooting or powering off, not just this service.
    #[cfg(target_os = "linux")]
    async fn system_stopping() -> bool {
        tokio::process::Command::new("systemctl")
            .arg("is-system-running")
            .output()
            .await
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "stopping")
    }

    /// The addresses peers may reach this endpoint at: the host's own, not
    /// loopback, link-local or the machines' bridge.
    async fn addrs(endpoint: &iroh::Endpoint, port: u16, machines: net::Cidr) -> Vec<String> {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let in_machines =
            |ip: &Ipv4Addr| u32::from(*ip) & u32::from(machines.mask()) == u32::from(machines.addr);
        let mut out: Vec<String> = endpoint
            .addr()
            .ip_addrs()
            .filter(|a| match a.ip() {
                IpAddr::V4(v4) => !v4.is_loopback() && !v4.is_link_local() && !in_machines(&v4),
                IpAddr::V6(v6) => !v6.is_loopback() && !v6.is_unicast_link_local(),
            })
            .map(|a| SocketAddr::new(a.ip(), port).to_string())
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// `dwfsd`'s socket to the control plane: root only.
    fn serve_upstream(path: &Path, up: Arc<upstream::Upstream>) -> anyhow::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
        let _ = std::fs::remove_file(path);
        let listener = tokio::net::UnixListener::bind(path)
            .with_context(|| format!("binding {}", path.display()))?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        tokio::spawn(async move {
            if let Err(e) = axum::serve(listener, upstream::router(up)).await {
                tracing::error!(error = %e, "serving dwfsd's upstream socket");
            }
        });
        Ok(())
    }

    async fn shutdown_signal() {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
}

/// Prepare Linux VM storage before the hostagent's multithreaded runtime is
/// created. The caller must follow this with [`lock_linux_storage`] on the
/// same thread.
#[cfg(target_os = "linux")]
pub async fn prepare_linux_storage(args: &Args) -> anyhow::Result<()> {
    anyhow::ensure!(
        args.tart_image.is_none(),
        "Tart requires an Apple Silicon Mac"
    );
    inventory::check_kvm()?;
    storage::prepare(
        &args.vm_dir,
        args.vm_disk.as_deref(),
        args.vm_dir_cap.as_deref(),
    )
    .await
    .context("preparing the machines' storage")
}

/// Lock the prepared mount's security flags in a less-privileged mount
/// namespace. Host root and the system manager remain trusted: they can enter
/// or replace this namespace. CAP_SYS_ADMIN held inside the namespace cannot
/// remove the locked flags.
#[cfg(target_os = "linux")]
pub fn lock_linux_storage(args: &Args) -> anyhow::Result<()> {
    if args.vm_disk.is_some() || args.vm_dir_cap.is_some() {
        storage::lock_prepared_mount(&args.vm_dir)?;
    }
    Ok(())
}

/// `program` as an absolute path, from PATH if it isn't one: the units that
/// run it don't have this process's PATH.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn executable(program: &str) -> anyhow::Result<String> {
    if program.contains('/') {
        return Ok(program.to_owned());
    }
    std::env::var_os("PATH")
        .iter()
        .flat_map(std::env::split_paths)
        .map(|dir| dir.join(program))
        .find(|p| p.is_file())
        .map(|p| p.to_string_lossy().into_owned())
        .with_context(|| format!("{program} isn't on PATH"))
}

/// Run a command; its stderr is the error.
pub(crate) async fn command(cmd: &mut Command) -> anyhow::Result<()> {
    let out = cmd
        .output()
        .await
        .with_context(|| format!("running {:?}", cmd.as_std().get_program()))?;
    if !out.status.success() {
        bail!(
            "{:?}: {}",
            cmd.as_std().get_program(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}
