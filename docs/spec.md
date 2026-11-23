# Anastro — Specification

**Status:** Draft  
**Scope:** Anastro end to end on the control-plane side: the node OS and services, configuration, management API, built-in Postgres, object storage (R2) for backups and workspace filesystems, the workspace filesystem (DWFS) including its runner engine `dwfsd`, Pi Durable runs with steering and rollback, the web UI, Cloudflare ingress, secrets, and testing. Worker hosts (Linux microVM hosts, Mac hosts) are specified separately and are referenced here only where they interact with the control plane.

---

## 1. Goals and non-goals

### Goals

1. **Appliance, not a server.** A control-plane node is an immutable, Nix-built image. Operators never install packages, edit files on the box, or SSH in.
2. **One config language for operators: TOML.** Nix builds the image; operators write `anastro.toml`. Nobody needs to know Nix to run a cluster.
3. **API-only management over iroh.** Every operation — apply config, upgrade, reboot, logs, Postgres status — goes through an authenticated API dialed by key.
4. **Postgres is part of the OS.** No separate database install. One node = single Postgres; three nodes = HA Postgres with automatic failover. Major-version upgrades are online, with no downtime (§6.5).
5. **Backups are a config switch.** `[backup] enabled = true` with R2 credentials gives continuous WAL archiving, scheduled base backups, point-in-time restore, and restore verification.
6. **Public ingress via Cloudflare Tunnel, and only for hooks and relays.** No public IPs or inbound ports; the API and UI are reached over iroh only, and the optional tunnel carries just webhooks, redirects, the signed `/.well-known/anastro` and relay traffic (§11.5).
7. **Secrets that are hard to leak and easy to use.** No secret values in TOML or git; one CLI for set/rotate; automatic unseal on boot; a recoverable operator bundle for disaster recovery.
8. **Workspace filesystems out of the box.** `[filesystem] enabled = true` plus an R2 bucket turns on DWFS: the control plane hosts the catalog, leases, branch heads, location index, GC and repacking, and runners store encrypted packfiles directly in R2.
9. **Durable threads with steering and rollback.** A thread is a Pi Durable conversation that starts with no machines and creates, attaches, spins down and detaches them as needed; you can steer it mid-flight, and roll back or fork the conversation and its machines' files together (§14).
10. **A modern web UI ships in the image.** A Vite + React app with T3 Code-style threads, diffs, approvals and terminals, plus the ops views (§15).
11. **One well-tested Rust project, OpenAPI-driven.** One Cargo workspace, one binary; every API defined by a committed OpenAPI document with Scalar docs and generated clients (§5.3, §16).
12. **Inference brokered by the control plane.** Link a Codex (ChatGPT) subscription or API keys once, from the UI or CLI; every control-plane node serves a model API to authenticated Pi sessions, and raw credentials never leave the control plane (§17).
13. **Real users and permissions.** Approved device keys for people (the CLI, the apps and the web UI through them), project-level sharing, agents that act strictly on someone's behalf, and an audit trail, enforced by one policy engine (§18).
14. **GitHub and secrets without long-lived credentials in machines.** Orgs connect a GitHub App and 1Password once; machines get repository-scoped, hour-long git tokens and per-machine secrets just in time, and agents can save new secrets to 1Password without the model ever seeing them (§19).

### Non-goals (v1)

- Multi-region control plane (one cluster = one site/region).
- Managing DNS through Anastro (configured in Cloudflare directly).

---

## 2. Architecture

```mermaid
flowchart TB
    subgraph Clients
      CTL["anastroctl<br/>device key"]
      WEB["Web UI · MCP clients"]
    end

    subgraph Cloudflare
      EDGE["Edge: TLS, WAF, Access"]
    end

    subgraph CP["Control-plane node (x1 or x3)"]
      MD["machined<br/>node API · config · upgrades"]
      API["apid<br/>cluster API · dwfs/1 · inference gateway · UI"]
      SCH["schedd<br/>scheduler · reconcilers · GC<br/>(leader)"]
      AGT["anastro-agents<br/>Pi Durable sidecar"]
      OPD["opd<br/>1Password resolver"]
      SEC["secretd<br/>internal secrets"]
      KEYD["keyd<br/>built-in key provider"]
      PG[("PostgreSQL + Patroni")]
      ETCD[("etcd<br/>Patroni only")]
      WALG["WAL-G"]
      CFD["cloudflared"]
    end

    AG["Worker hosts<br/>host agent · dwfsd · machines"]
    R2B[("R2: backups")]
    R2W[("R2: workspaces")]
    EXT["GitHub · 1Password · model providers"]

    CTL -- "iroh" --> MD
    CTL -- "iroh" --> API
    WEB --> EDGE -. tunnel .- CFD --> API
    AG -- "iroh: agent, dwfs/1, git and secret requests" --> API
    AG -- "lease-scoped temp creds" --> R2W
    AG -- "unwrap with lease token" --> KEYD
    API <--> AGT
    API --> OPD
    API --> PG
    AGT --> PG
    SCH --> PG
    SCH --> R2W
    PG <--> ETCD
    PG --> WALG --> R2B
    SEC --> API
    API --> EXT
    OPD --> EXT
```

### 2.1 Services on every control-plane node

Every service we write is a role of one Rust binary, `anastrod`, run as its own systemd unit (§16.1). The rest are pinned third-party components.

| Service | Role | Leader-only? |
|---|---|---|
| `machined` | Applies config, manages services, A/B upgrades, exposes the **node API** (`anastro/node/1`). PID-1-adjacent supervisor (runs under systemd). | No |
| `apid` | **Cluster API** (`anastro/api/1`) over iroh and HTTPS; agent gateway (`anastro/agent/1`); **DWFS control API** (`dwfs/1`: leases, head CAS, location index, retain sets, temp credentials); **inference gateway** (§17); event streaming. Stateless. | No (active-active) |
| `schedd` | Scheduler, reconcilers (machines, pools, leases, host health), **DWFS GC, repacking and usage accounting** (keyless). | **Yes** — `pg_try_advisory_lock` |
| `keyd` | Built-in DWFS key provider (§13.13). Runs only when `[filesystem.keys] provider = "builtin"`. | No |
| `anastro-agents` | Pi Durable sidecar (TypeScript): hosts threads (§14.9). Threads are claimed via Postgres leases. | No (active-active) |
| `opd` | 1Password resolver: reads and saves project secrets with the org's service account tokens (§19.4). Sandboxed; only `apid` talks to it. | No |
| `anastro-op-sdk` | 1Password's JavaScript SDK for `opd` (§19.4): socket-activated, no key, no state; only `opd` talks to it. | No |
| `postgresql` + `patroni` | Built-in database, replication, failover. | Primary is elected |
| `etcd` | Distributed config store used **only** by Patroni for leader election. Not used by application code. | Raft leader |
| `wal-g` | WAL archiving (on primary) and scheduled base backups to R2. | Primary only |
| `cloudflared` | Tunnel connector replica (§11.5), as its own user, limited by the firewall to Cloudflare's edge and its ingress. Stopped by the watchdog while the local hooks listener fails `/healthz`. | No |
| `secretd` | Holds the cluster key-encryption key (KEK) in memory; decrypts secrets for local consumers. | No |
| `anastrod relay` | iroh relay for enrolled endpoints, behind the cluster tunnel on this node's own hostname (§11.3). Runs when `iroh.run_relay = true`. | No |

### 2.2 Cluster sizes

| Nodes | Postgres | etcd | Tolerates |
|---|---|---|---|
| 1 | Single instance, no Patroni | Not started | Nothing (rely on backups) |
| 3 | Patroni: 1 primary + 2 replicas, quorum-synchronous | 3 members | 1 node failure |
| 5 | As above, 4 replicas | 5 members | 2 node failures |

Even numbers are rejected by config validation.

### 2.3 Converged mode (control plane + worker on the same node)

A node may run both roles: `roles = ["controlplane", "worker"]`. The same Anastro image contains the Linux worker stack (host agent, Cloud Hypervisor, microvm.nix closures, virtiofsd), so converged mode is a config choice, not a different image. This is the intended setup for a **single-node test cluster** and for small 3-node clusters where separate worker hardware isn't justified.

```mermaid
flowchart TB
    subgraph Node["Converged node"]
      subgraph SYS["system.slice (reserved)"]
        MD[machined] --- API[apid] --- SCH[schedd]
        PG[(PostgreSQL)] --- SEC[secretd] --- CFD[cloudflared]
      end
      subgraph WL["workloads.slice (capped)"]
        HA[hostagent] --> CH1[Cloud Hypervisor microVM]
        HA --> CH2[Cloud Hypervisor microVM]
      end
    end
    D1[(Disk 1: OS + Postgres)] --- SYS
    D2[(Disk 2: VM rootfs, layers, snapshots)] --- WL
```

**What changes on a converged node**

| Area | Behavior |
|---|---|
| Services | `hostagent` runs alongside CP services and registers with the local `apid` over iroh (`anastro/agent/1`, loopback path) exactly like a remote worker. The scheduler treats it as a normal host. |
| Resource isolation | CP services run in `system.slice` with guaranteed `CPUWeight`/`MemoryMin`; VMs run in `workloads.slice` capped by `max_cpu`/`max_memory`. Postgres and etcd I/O get higher `IOWeight`. |
| Storage | VM rootfs, `fs` layer cache, and microVM snapshots go on `node.worker.vm_disk`. If unset (allowed only in single-node mode), they use a capped directory on `EPHEMERAL` with a disk quota. |
| Scheduling | Converged nodes carry the taint `controlplane:trusted-only` while the cluster has dedicated workers, and are scored **last**, so multi-node clusters prefer dedicated workers. A cluster with no dedicated workers (a single node, or only converged ones) drops the taint automatically: its control plane is all there is to run machines. |
| Devices | No GPU/USB passthrough on converged nodes in v1. |
| Upgrades | A node that reboots (an upgrade, a config change, a reset) is drained first: its running machines **live-move** to other hosts and keep running, and it takes none until it's back (§9.6). On a single-node cluster there's nowhere to move them: they're paused and saved to `vm_disk` across the reboot, and resume where they were. |

What's built so far: `schedd` places machines this way. A host's node is converged when it's also a registered control-plane node (`auth.nodes`); such a host carries `controlplane:trusted-only` while some host is a dedicated worker (one that isn't a control-plane node), and a machine lands on it only if it lists the taint in its `tolerations` (there's no trusted-workload policy beyond that yet). Of the hosts a machine fits on, dedicated workers come first, then hosts that list its environment, then the one with the most memory left. A host offers what's within `max_cpu`/`max_memory`. On a converged node `machined` renders the reservations as drop-ins: `system.slice` gets `CPUWeight=1000`, `IOWeight=1000` and `MemoryMin` of Postgres's reservation (below), and Postgres (or Patroni and etcd) `IOWeight=1000` within it; `workloads.slice` keeps the default weights under its `CPUQuota` and `MemoryMax`. Not yet: a `MemoryMin` for `apid`, `schedd` and the other control-plane services beyond Postgres's share, and I/O weights that take effect without the BFQ scheduler.

**Security note:** a VM escape on a converged node reaches the database, the in-memory KEK, and the cluster CA. Use converged mode for trusted workloads and testing; run untrusted workloads on dedicated workers.

**Validation rules**

- `worker` role requires `/dev/kvm` (checked in maintenance mode preflight).
- `max_memory` + Postgres `memory` reservation must leave ≥ 2 GiB for the OS.
- Multi-node clusters with converged nodes must set `vm_disk` (separate from Postgres storage).

What's built so far: the last is a config rule (`anastro_config::validate`). The first two are checked against the hardware, in maintenance mode before a first config is taken (over the API or from a seed, which is then dropped) and on a running node at `ConfigDiff` and apply: a config with the worker role is refused where `/dev/kvm` doesn't open, and where `max_memory` (a share or an amount) and Postgres's reservation leave less than 2 GiB of the node's memory. Postgres's reservation is `postgres.memory`, an amount or a share, `auto` being its `shared_buffers`, a quarter of the node's memory; a worker-only node reserves none. Unset, `max_memory` is all that leaves. `GET /v1/maintenance` reports `kvm` and `memory_bytes`, and `anastroctl node inspect <ticket>` shows them.

What's built so far: the host agent (`anastrod hostagent`, `crates/hostagent`) on converged and worker-only nodes. With the worker role, `machined` adds `anastro-hostagent` to the node's services (and `anastro-dwfsd` with the filesystem on, when the image has the unit) and renders `node.worker` into its environment: `vm_disk` (formatted if it has no filesystem, mounted at `/var/lib/anastro-vms`), or without it a filesystem image of half the node's disk mounted there; `max_cpu` and `max_memory` (in bytes, as checked above), which also become `workloads.slice`'s `CPUQuota` and `MemoryMax`; `[machines.nix]` (§14.2); and `network.private.cidr`, which machines may never reach. Applying a change to `node.worker` reloads the slices and restarts the host agent, whose machines keep running. With `[machines.package_firewall]` on (the default) and the image's `anastro-egress` unit, `machined` also starts the machines' egress proxy before the host agent, whose rules send machines' web connections through it: it logs each one's hostname, passes it on, and checks those to the npm, PyPI, crates.io, Go, RubyGems and Maven Central registries against OSV and a cooldown (`docs/package-firewall.md`). Not yet: on macOS workers. A **worker-only node** (`roles = ["worker"]`) runs nothing else: no Postgres, etcd, `apid`, `schedd`, relay or private-port firewall; it needs only the secrets `machined` itself reads (the OTLP headers, §8.7), takes no backups and raises none of the database's alerts. Its config reaches it as any node's does (§4.4), signed with its own endpoint, which pins it; each control-plane node's signed config names the workers' endpoints too, which is how `apid` checks a worker's proof, so a new worker is added to the client's context and `anastroctl cluster apply` goes to the control plane as well. Its `machined` has no database to follow, so it admits only the config's operator keys (§11.4): reach its node API with `--as-operator`. The host agent has its own iroh key (`/var/lib/anastro-hostagent`); `machined` signs `node_proof_message` of its endpoint ID with the node's key into `/run/anastro/hostagent/proof.json`, with the control-plane nodes to register with (this one on loopback first, then the others the signed config names). It registers over `anastro/agent/1`, heartbeats, and converges on the desired set. A worker that can't reach the control-plane nodes directly goes through their relays (§11.4): its config carries each one's `node.iroh.relay_url` (`iroh.control_plane_relays`, filled in when rendering, like `network.private.members`), the proof passes them on, and the host agent homes on its node's relay, presents its proof to every one of them, and lists its relay in its inventory's `addrs`, through which `apid` dials it back. Machines' memory is shared memory (virtio-fs needs it), mapped in huge pages where Cloud Hypervisor asks: the node image sets `transparent_hugepage/shmem_enabled` to `advise`, where the kernel's default `never` maps it in 4 KiB pages, which makes a guest's filesystem-heavy work (Nix unpacking nixpkgs or a package) several times slower under nested virtualization (on a Mac's KVM dev cluster, a first `nix profile add nixpkgs#go` at 1 GiB took 6 minutes with `advise`, and didn't finish in 15 with `never`). The host agent waits for Cloud Hypervisor's API to answer, not just for its socket to appear, before restoring or booting a VM into it. Each machine is one `cloud-hypervisor` (as user `anastro-vm`, sandboxed) and one `virtiofsd`, transient systemd units in `workloads.slice`, driven through Cloud Hypervisor's REST API: the guest image's root filesystem read-only as `/dev/vda` (`--guest-image`, `services.anastro.guestImage`: a directory with `kernel`, `rootfs`, and optionally `initrd` and `cmdline`), the machine's own ext4 disk as `/dev/vdb`, vsock CID 3 for the guest agent, and the workspace as virtio-fs tag `workspace` (§13.15). A restarted host agent adopts the VMs still running, and a VM that exits is started again, while the control plane is unreachable too. Machines sit on bridge `anbr0` (the host is 10.213.0.1/16, and every host's bridge has the same MAC), each on a tap named after it on an isolated bridge port with one address, its own: a slot `apid` gives it, unique in the cluster, so it's the same on any host and a live move keeps it (§9.6); passed to the guest as the kernel's `ip=`, and NAT out of the host; nftables drops traffic between machines, to the host (but replies), to private, shared, link-local and special-purpose ranges, multicast and the reserved block, to every network the host routes to other than by its default route (the LAN it's on whatever its addresses, and any VPN's or static route's, in any routing table; none wider than a /8, so a VPN that takes all traffic with 0/1 and 128/1 leaves the internet reachable), and from any MAC or address but the machine's own. The host agent reads the host's routes each time it loads the firewall, and every 10 s loads it again if they changed (a new DHCP lease, a VPN coming up). `anastro/host/1` serves exec, signals and terminals (§14) over Cloud Hypervisor's hybrid vsock to the guest agent, to the endpoints the last heartbeat trusted; `anastro/migrate/1` takes live moves from the host each one names (§9.6). The inventory has the CPUs and memory within the caps, `vm_disk`'s size, the Cloud Hypervisor version and a migration group (§9.6); the host agent doesn't start without `/dev/kvm`. Tested with stand-ins for Cloud Hypervisor and the guest agent, and on KVM in a container, with VMs as plain processes and as systemd units in `workloads.slice` run as `anastro-vm` (`crates/hostagent/tests/kvm.sh`): boot, exec, signal, terminal, the disk and workspace, egress, isolation, adoption, stop and start, destroy; and end to end through `anastroctl` on a converged node and on a worker-only node that joins it, each the node image's services in a container (`just kvm-e2e`, §16.3): the worker's seed config names no endpoints, so its host agent waits until `anastroctl cluster apply` gives both nodes configs pinned to their endpoints, then registers with the converged node's `apid` over iroh, runs machines with its own `dwfsd` mounting their workspaces (leases and grants in its host agent's name, `dwfs/1` and `dwfs-key/1` forwarded to the other node), and machines move between the two, gracefully and live (§9.6, §13.7). Terminals get `MachineSpec.env` like commands do (the guest protocol's `Terminal` has an `env`). Each machine has a second host port beside the one git credentials use (§19.3), vsock port 1026, for the inference gateway: the only way a machine reaches the control plane over the network, and only to the gateway's model endpoints with its machine token (§17.4), and to the host-authenticated Git broker (§19.2). Dedicated Linux workers can assign GPU PCI devices and whole USB controllers through VFIO: `[node.worker.devices]` maps `gpu:<name>` or `usb:<name>` to a PCI sysfs path, and a machine requests those names in `capabilities`. Every member of an IOMMU group must be assigned together and already bound to `vfio-pci`; the agent never rebinds host devices. Converged nodes and Tart reject passthrough. GPU machines need a Nix guest image with their driver kernel and firmware (`lib.guestEnvironment` accepts `guestKernel` and `firmware`); the base kernel supports xHCI USB controllers and ACM/FTDI/CP210x serial devices. Devices are exclusive while compute runs, and require graceful moves and checkpoint/stop rather than VM-state saves. Contract and sysfs-fixture tests cover this; physical GPU/USB operation has not been verified. Not yet: worker nodes that follow the cluster's enrolled devices, and a NixOS VM test of a worker-only node.


### 2.4 Hardware: facts, health and benchmarks

Every node reports what its hardware is, how healthy it is and how fast it measured, so people and agents can choose where work runs: through the cluster API, and so through Anastro's MCP server (§18.2), whose tools are the API's operations.

| Part | What | When |
|---|---|---|
| Facts | CPU vendor, model, sockets, cores, threads (performance and efficiency cores where the CPU has both), top clock, L2 and L3, NUMA nodes, the instruction-set extensions placement may ask for (`avx2`, `avx512f`, `amx_tile`, `sha_ni`, `sve2`, …); memory total, module type, speed and ECC; each disk's kind (NVMe, SSD, HDD, virtual), model, serial, firmware and size; the volume each role keeps its data on (`system` on `EPHEMERAL`, `postgres`, `vm_disk`, `objects`) with its filesystem, size, free space and the disks under it; GPUs; NICs' link speed; the machine's vendor, product and BIOS, and the hypervisor the node itself runs under, if any | At start, and every minute |
| Health | SMART for each disk (overall result, NVMe critical warning, spare below its threshold, endurance used, media errors, reallocated and pending sectors, temperature, power-on hours, data written); ECC errors the kernel counted (EDAC); CPU thermal throttling since boot. Each part is `ok`, `warn`, `failing` or `unknown` (no SMART on a virtual disk), the node the worst of them, with the reasons | Every 15 minutes |
| Benchmarks | CPU: a fixed integer workload (fill, sort and sum 1 MiB), rounds a second on one thread and on all; memory: copy bandwidth on all threads (as STREAM counts it) and the latency of a dependent random load beyond the caches; each volume, with fio on a file of up to 1 GiB: sequential read and write (1 MiB at depth 16), random 4 KiB reads and writes at depth 32, and a 4 KiB write with `fsync` one at a time, a database commit's wait (p50, p99) | Once before a node takes work, and on request |

**Collecting.** `machined` collects on every Linux node: sysfs, `/proc` and `dmidecode` for facts, `smartctl` for disks (the image carries smartmontools, fio, dmidecode and pciutils), and writes the report to `/run/anastro/hardware.json`, readable by every service. A benchmark is the same code on every node, so nodes compare: CPU and memory in the process, fio on each role's directory, once per filesystem. It runs with `O_DIRECT`, and without it where the filesystem refuses it (tmpfs, overlayfs), which the result says. It's kept on `/var` with the hardware's **fingerprint** (CPU, memory modules, disks) and the benchmark's version: a report whose benchmark ran on other hardware, or with another version, is `benchmark_stale`, and a new one is due.

**When it runs.** A benchmark slows what runs beside it, and they skew it, so it runs before the node takes work and when asked, never on a timer. A worker's host agent asks `machined` for one before it registers, when the report is stale (a new node, new hardware, a new benchmark version), and waits for it, five minutes at most; a node without a host agent (control plane, storage) runs it itself once its services first pass readiness (§9.3). Asked for at any other time, it's refused while machines run on the node (`benchmark_status.state = "refused"`) unless forced. One runs at a time.

**Publishing.** Whichever of the node's services reaches the database publishes the report to `machines.node_hardware` when it changes: `apid` on a control-plane node, the objects gateway on a storage node, and on a worker the host agent, in its heartbeat, which `apid` records under the host's registered node only. A change of health is an event, `node.hardware_health` (`node:<name>`, with the reasons). A benchmark asked through the API is a row's `benchmark_requested_at` (event `node.benchmark_requested`, with who asked); the node's publisher passes it to `machined` as a file, and the row clears once the report shows it taken.

**Derived capabilities.** A worker's host agent adds what its hardware offers to its inventory's capabilities, which machines can require (§14): `cpu:<vendor>` (`intel`, `amd`, `apple`, `arm`, …), `cpu:<feature>` for each extension above, `mem:ecc`, and `disk:nvme`, `disk:ssd` or `disk:hdd` for the disks under `vm_disk`. It looks at `vm_disk` itself, mounted by then. Placement's ranking doesn't use the benchmarks.

**Scores.** The API compares each measure with the cluster's median over nodes with a current benchmark, as a ratio where higher is better (a latency's inverse): `cpu_single`, `cpu_multi`, `memory_bandwidth`, `memory_latency`, and per volume role `<role>_seq_read`, `<role>_rand_read` and `<role>_fsync`. A measure fewer than two nodes have gets no score.

**API.**

| Operation | What |
|---|---|
| `GET /v1/cluster/hardware` (`list_node_hardware`) | Every node's summary: CPU, memory and one line per volume and GPU, health and its reasons, scores. `?details=true` adds each full report |
| `GET /v1/cluster/nodes/{node}/hardware` (`get_node_hardware`) | One node's, with its full report |
| `POST /v1/cluster/nodes/{node}/hardware/benchmark` (`benchmark_node`, operator) | Ask for a benchmark; `?force=true` runs it beside machines |
| `GET /v1/hosts`, `GET /v1/hosts/{host}` | Each host's node summary as `hardware` |
| Node API `GET /v1/hardware`, `POST /v1/hardware/benchmark` | The node's own report, from `machined`, without the database |

`anastroctl cluster hardware list` prints each node's summary (`--json` for every report), `show <node>` one report, and `benchmark <node> [--force]` asks for one and waits for its result.

What's built so far: all of the above on Linux nodes. A macOS worker's host agent, which runs without `machined`, collects facts with `sysctl` and `system_profiler` and SMART where smartctl is installed, and publishes them in its heartbeat, with no benchmark. Not yet: node-to-node network throughput and latency (a pairwise measurement, with the peer transport), the web UI's view, and scores in placement's ranking.
---

## 3. The OS image

### 3.1 Build

- Built from a single flake: `nix build .#anastro-image` produces:
  - `anastro-<ver>.iso` (installer + maintenance mode)
  - `anastro-<ver>.raw` (direct disk image)
  - `anastro-<ver>-pxe/` (kernel, initrd)
  - `anastro-<ver>.efi` (signed Unified Kernel Image used for A/B updates)
- All service versions (Postgres major/minor, etcd, Patroni, WAL-G, cloudflared, iroh) are pinned by the flake and change only with an image release.
- **The image carries no cluster config.** It is the same for every node of every cluster: every service is installed but dormant. `machined` renders each one's settings from the node's config (§4) into `/run/anastro` and starts the ones the node needs: Postgres alone, or etcd and Patroni, then `apid` and the relay. On every boot it renders again from the config on `STATE`. It also loads the firewall table that opens the cluster's ports to `network.private.cidr`, and configures the network: until it has a config every interface uses DHCP; then it renders `node.network.interfaces` (matched by `mac` or `name`) into systemd-networkd files that take precedence, before anything else, so even a sealed node (§8) is reachable at its own address. Every 10 seconds after that it checks the node against the config: it puts back rendered files changed outside it, reloads the firewall table if something dropped it, and starts units systemd gave up on. A unit someone stopped stays stopped, and a running unit isn't restarted for a file put back.
- **What's built today** (`nix/modules/image.nix`): a raw disk image made with systemd-repart. It has an ESP holding systemd-boot and the UKI (`anastro_<ver>.efi`), and the Nix store as a read-only erofs partition labeled `anastro_<ver>`, checked by dm-verity: a hash partition beside it (`anastro_<ver>_verity`) holds the hash tree, and the UKI carries its root hash (`usrhash=`). systemd finds both partitions by their UUIDs, the root hash's halves, mounts the verified store at `/usr`, and `/nix/store` binds `/usr/nix/store`; a block that doesn't match the hash tree reads as an I/O error. `/` is a tmpfs. On first boot, systemd-repart in the initrd turns the rest of the disk into `/var` (`STATE`: configs, keys, sealed secrets, Postgres), which also keeps the machine ID, so the node's identity survives reboots. `/var` is LUKS2 with one key slot, the key sealed by the node's TPM to PCR 7 (the Secure Boot state: on, the PK, KEK, db and dbx, and the certificate that verified what booted) and, in an image with Secure Boot keys, to a signed PCR 11 policy, and opened in the initrd with `systemd-cryptsetup` (`tpm2-device=auto`, no passphrase prompt) once `systemd-pcrphase-initrd` has measured `enter-initrd`. PCR 11 holds what systemd-stub measured of the UKI (kernel, initrd, the command line with the root hash, os-release, the PCR public key) and the boot phases since; ukify signs the values it takes from entering the initrd to the running system with the image's PCR key (the UKI's `.pcrsig`, the public key in `.pcrpkey`), and the key slot is bound to that public key (`--tpm2-public-key`, PCR 11), not to the values: any UKI the key signed opens it, a new release's too, and no other. So the disk opens only on the machine that sealed it, with Secure Boot on, booting a UKI signed with the image's db key whose PCR 11 values its PCR key signed; an image signed with other keys, Secure Boot off, or a UKI changed after signing leaves it locked. The installer's UKI isn't PCR-signed: signed with the same db key, it would otherwise open any installed node's `/var`. **Downgrades** are refused by epoch (`anastro.image.epoch`, default 1, raised by a release older ones mustn't come back after, such as a security fix). A UKI's PCR 11 values are signed once for each epoch up to its own, each under the policy reference `anastro-epoch-<n>` (systemd-measure's `--policyref`), and the key slot is sealed to one reference: the first boot's systemd-repart and the installer seal it to the image's epoch. Once a boot is complete (blessed, or not a new version), `anastro-var-epoch` seals it again to the booted release's epoch if it was sealed to an earlier one (`systemd-cryptenroll --unlock-tpm2-device=auto`, which checks the new slot opens with the booted UKI's signatures before the old one goes); a `/var` sealed to PCR 7 alone moves onto the policy the same way. A release of a later epoch still opens a `/var` sealed to an earlier one, so its upgrade, and the fallback if it isn't healthy, work as before; from its blessing on, no release of an earlier epoch opens it. Releases of one epoch can replace each other. A counted boot (a new version) that can't open `/var` reboots, so systemd-boot falls back to the version before instead of the node waiting in the initrd. The PCR key itself can't be rotated: a `/var` sealed to one key opens only UKIs that key signed. There is no recovery key: a node whose TPM won't unseal (a new TPM, or a firmware or dbx update that changes PCR 7) is reinstalled and rejoins (§9.4), its data coming back from its peers and backups. A node without a TPM can't be installed. Nodes installed before `/var` was encrypted need reinstalling: a new version would find no LUKS header, never get healthy, and roll back. The first-boot repart works on the disk holding the ESP systemd-boot booted from (`LoaderDevicePartUUID`), so the image boots from whichever disk it was written to. The installer (`system.build.installer`, a raw image for a USB stick) is the same store and hash partitions with another ESP, whose UKI boots them with `anastro.installer` on the kernel command line: nothing is mounted on `/var` (it stays on the root's tmpfs), the first-boot repart doesn't run, and `machined` is in install mode, so it's always in maintenance mode. Its two partitions have UUIDs of their own (derived from the root hash; its UKI names them with `systemd.verity_usr_data=`/`_hash=`), so an installed node never mounts its store from an installer left plugged in. A first config makes `machined` write the image to the config's `node.install_disk` with systemd-repart: the ESP (from the installer ESP's `/anastro`, which holds the installed UKI), slot A (the installer's store and hash partitions, block for block, under the root hash's UUIDs), an empty slot B, and `/var` (sealed to this machine's TPM) holding the node's key and the config, so the installed node keeps the endpoint ID the operator saw. It then puts the installed disk's systemd-boot first in the firmware's boot order (`bootctl install`) and reboots into it. It refuses to install to its own disk or to a partition. The installer ISO (`system.build.iso`, `anastro-installer_<ver>.iso`) is for servers installed over BMC virtual media (iDRAC, iLO), which present it as a CD-ROM, on which Linux sees no partitions. It is a hybrid ISO, so it also boots written to a USB stick: its ESP (systemd-boot and its UKI) is El Torito's EFI boot image, a file inside the ISO9660 volume that the GPT also marks as an ESP. At 114 MB it is larger than El Torito's load size can say, so that is 0, which UEFI firmware reads as "to the end of the volume" (edk2, from the volume's size): an ESP appended after the volume didn't boot as a CD in AAVMF. The ISO9660 filesystem also holds the installed node's ESP under `/anastro` and slot A's store and hash tree (the release's two images) as files under `/store`. Its UKI is the installer's with `anastro.iso=<volume ID>` (`ANASTRO_` and the root hash's first 16 hex digits) instead of partition UUIDs: the initrd mounts the ISO by its volume ID at `/run/anastro-iso` and attaches the two files as read-only loop devices, which a udev rule names `/dev/disk/anastro-installer/{store,verity}` for the UKI's `systemd.verity_usr_data=`/`_hash=` (by the name losetup gives the kernel: after the switch to the system, the backing file's path reads as `/store/…`); dm-verity checks them against the root hash as it would partitions. Files rather than partitions, because a volume ID finds the ISO the same way on a CD-ROM and on a USB stick. From there it is the installer: `machined` copies slot A from the loop devices and the ESP from the ISO's `/anastro`. Nothing else names those loop devices, so an installed node never mounts its store from an ISO left in the drive either. The image is kept small (`nix/modules/slim.nix`): NixOS's image-based-appliance and perlless profiles (no Perl, no docs, `/etc` as an overlay, users from userborn), no second copy of the kernel and initrd in the store (they're in the UKI), no device trees, no sound, video-capture, Wi-Fi, Bluetooth, sensor or GPU modules beyond the console's, Patroni with only its etcd3 and Postgres dependencies, the etcd server without `etcdctl`/`etcdutl`, `anastrod` built with LTO and without `anastroctl` (a separate `ctl` output), and the store compressed with zstd. On aarch64 a release is a 353 MB store image, a 3 MB hash partition image (its hash tree at 4 KiB verity blocks, without the zeros after it) and a 97 MB UKI (the arm64 kernel is uncompressed: nixpkgs installs `Image`, not the zboot `vmlinuz.efi`), and the installer a 958 MB disk image (409 MB with zstd: most of its 512 MB ESP is empty); the store's closure is 850 MB before compression, from 1.75 GB. The largest parts left are Python for Patroni (147 MB, its static library included), the kernel modules (65 MB), WAL-G (63 MB), systemd and glibc. The single-node VM test installs this way, onto an empty disk; the ISO VM test does the same from the ISO as a CD-ROM, then boots the installed disk with the ISO still in the drive and without it; the HA test boots every node from a copy-on-write copy of the installed image. The store's erofs uses 4 KiB blocks (`FileSystemSectorSize=4096`): systemd-repart 261.3 and later otherwise make 512-byte blocks in a 512-byte-sector image, whose checksum libblkid 2.42 can't verify (fixed in util-linux after 2.42.4), so udev finds no filesystem on `/dev/mapper/usr`, marks it not ready, and the boot waits for it forever. That is what fails nixpkgs' own `appliance-repart-image-verity-store` test since systemd 261.3. **Secure Boot:** built with `anastro.image.secureBoot.publicKeys`, a directory containing only the signed enrollment variables, db certificate and PCR public key, Nix produces reproducible unsigned artifacts. `system.build.secureBootSign` is a local command that takes the separate private directory only at runtime, PCR-signs the installed UKI, db-signs systemd-boot and every UKI, and writes the deployable copy outside the Nix store. Private key paths and contents are not evaluation or derivation inputs, so builders and caches never receive them. `nix run .#secureboot-keys -- <dir>` creates `<dir>/public` and `<dir>/private`; only `public` is passed to Nix. The ESPs carry `loader/keys/auto/{PK,KEK,db}.auth` with `secure-boot-enroll if-safe`: in a VM whose firmware is in setup mode systemd-boot enrolls them on its own and reboots; on hardware, put the firmware in setup mode and pick the enroll entry in systemd-boot's menu. `bootctl install` puts the system's unsigned systemd-boot on an installed ESP, so `machined` copies the image's signed one back over it. Operators who used the retired combined `secureBoot.keys` directory must rotate PK, KEK, db and PCR keys, then reinstall nodes, because those private keys may remain in world-readable stores, remote builders or caches. A node whose config sets `node.boot.secure_boot` isn't healthy (`secure-boot` in `GET /v1/health`) unless the firmware booted it with Secure Boot on, so a new version that boots without it is never kept. The VM tests sign with public dev keys (`nix/dev/secureboot`) and check Secure Boot is on after install and on every HA node. The single-node VM test checks that `/var`'s only key slot is the TPM's, sealed to PCR 7 and to PCR 11 as signed for epoch 1 by the key the booted UKI carries; that it opens with the booted UKI's signatures, and with PCR 11's current value signed by the dev PCR key but not by another key; that a copy sealed again for epoch 2 no longer opens with the booted UKI (epoch 1), only with a signature for epoch 2; and that it no longer opens once PCR 11 changes (until the new value is signed), or PCR 7 does. Every HA node's first boot encrypts its `/var`; the HA test's version 2 is of epoch 2, and once it's healthy every node's `/var` is sealed to epoch 2. Not yet: rotating the PCR key without reinstalling nodes.
- **Release freshness correction:** releases within one epoch do not freely replace each other. The operator-signed `(epoch, generation)` tuple is ordered lexicographically, and a node admits only a tuple strictly above both its immutable image tuple and highest successfully booted and blessed tuple. This rule supersedes the older same-epoch sentence in the disk-layout summary above; version strings remain labels.
- **Production security policy:** the production image mode now requires the public Secure Boot enrollment files, db certificate, and PCR public key at evaluation. `/var` always binds to PCR 7 and signed PCR 11 epoch policy in this mode. The unsigned derivations are signing inputs, not releases, and carry a refusal marker until the external signer adds both signatures and security metadata. `anastro.image.development = true` is the only keyless image mode; it emits explicitly named development outputs and warnings. Existing PCR7-only nodes must be reinstalled one replica at a time because the node will not bless or migrate an incompletely bound boot.
- Release artifacts are published to an OCI registry (`ghcr.io/<org>/anastro:<ver>`) and signed (cosign). `machined` verifies signatures before staging an upgrade.

### 3.2 Disk layout

| Partition | Size | Mount | Contents | Encryption |
|---|---|---|---|---|
| `EFI` | 512 MiB | `/boot` | systemd-boot, UKIs | — |
| `A` | 2 GiB | `/` (read-only, erofs) | OS image slot A | dm-verity |
| `B` | 2 GiB | `/` (read-only, erofs) | OS image slot B | dm-verity |
| `STATE` | 128 MiB | `/state` | Applied config, node iroh key, sealed KEK, cluster membership | LUKS2, TPM2-sealed |
| `EPHEMERAL` | rest (or separate disk) | `/var` | Postgres data, etcd data, WAL spool, logs, caches | LUKS2, TPM2-sealed |

- Postgres data may live on a dedicated disk: `[node.storage] postgres_disk = "/dev/nvme1n1"`.
- `anastroctl node reset` erases the node's cluster state, keeping its key, and returns it to maintenance mode; `anastroctl node reset --full` wipes the key too and has the next boot make `STATE` again (§9.4).

### 3.3 Hardening

- No SSH daemon, no interactive shell, no package manager in the image.
- Production nodes require Secure Boot with signed UKIs by default. TPM2 PCR 7 and a signed PCR 11 epoch policy bind disk unlock to the firmware state and signed image. Setting `secure_boot = false` is an explicit development-only config choice and production images still refuse to become healthy.
- Inbound ports: only the private-network ports in §11. No public ports (ingress is via outbound tunnel; iroh is outbound/hole-punched).
- Kernel lockdown, read-only root, `/var` mounted `nodev,nosuid`.

### 3.4 Boot modes

| Mode | When | Behavior |
|---|---|---|
| **Maintenance** | First boot from ISO with no config, or after a reset | Generates node iroh key (after a reset that kept it, uses that one), prints its endpoint ticket (`<endpoint id>@<addr>,…`) on console and as a QR code, and serves the maintenance API (`api/openapi/maintenance.json`) on `anastro/node/1` to anyone: `anastroctl node inspect <ticket>` shows its disks and interfaces, `anastroctl cluster apply -n cp1 --maintenance <ticket>` hands it a first config that vouches for itself (§4.4). Also takes one from an `ANASTROCFG` disk, except after a reset that kept its key (§9.4) |
| **Installing** | Config received, booted from the installer | Partitions `install_disk`, writes image to slot A, writes the node key and config to `STATE`, makes the disk the first boot entry, reboots. `apply --maintenance` reports the disk, or why it couldn't, and the node keeps no config then |
| **Running** | Normal | Starts services per role and config |
| **Recovery** | Health checks fail after an upgrade | systemd boot counting falls back to the previous slot (§9) |

---

## 4. Configuration

### 4.1 Principles

- **TOML only.** One cluster file plus one small file per node. Both live in git.
- **No secret values.** Any field that is a secret takes a reference: `"secret:<path>"`. Validation fails on anything that looks like a literal credential in a secret-typed field.
- **Declarative and validated.** `anastroctl cluster validate` checks schema, cross-field rules (odd node counts, every `store =` reference resolves to a defined `[storage.<name>]`, backups and workspaces don't share a bucket, `pitr_window ≤ filesystem.gc.delete_after`), and that every referenced secret exists.
- **Merge model:** effective node config = `anastro.toml` ⊕ `nodes/<name>.toml` (node file wins on conflicts), plus `network.private.members`: each control-plane node's private address, from the first address of its first interface. A node receives only its own config, and etcd, Patroni and `apid` need to reach the others. `anastroctl cluster config render -n cp1` shows the result.

### 4.2 `anastro.toml` (cluster)

```toml
# anastro.toml — committed to git. Contains NO secret values.

[cluster]
name = "prod"
id   = "c_01JC8Q4M0Z"            # generated by `anastroctl cluster init`; never edit
control_plane = ["cp1", "cp2", "cp3"]
operator_keys = ["3b6a27bc…"]    # who may sign configs (§4.4): `anastroctl cluster key operator`

[cloudflare]                     # §11.5: a locally managed tunnel, ingress rendered by machined
enabled        = true
tunnel_id      = "6ff42ae2-765d-4adf-8112-31c55c1551ef"
credentials    = "secret:cloudflare/tunnel_credentials"
hooks_hostname = "hooks.anastro.example.com"   # webhooks, redirects, /.well-known/anastro
healthz_watchdog = true          # stop a node's cloudflared while its hooks listener fails /healthz

[iroh]
run_relay = true                 # each CP node runs a relay at its node.iroh.relay_url (§11.3);
                                 # the tunnel routes that hostname to the node's private address
relays    = []                   # extra relays not run by CP nodes (fallback hosts, roles = ["relay"])

[network.private]
cidr = "10.10.0.0/24"            # Postgres, etcd, Patroni traffic stays here

[network.wireguard]
enabled = false                  # true to auto-mesh CP nodes across sites (§11.2)

[postgres]
mode            = "auto"         # "single" | "ha" | "auto" (by control_plane count)
synchronous     = "quorum"       # "off" | "quorum" | "all"
max_connections = 200
memory          = "auto"         # derives shared_buffers etc. from node RAM
extensions      = ["pg_stat_statements"]

[postgres.upgrade]                # online major upgrades (§6.5)
max_write_pause = "5s"            # abort cutover and stay on the old version if exceeded
rollback_window = "24h"           # reverse replication keeps the old version current this long
auto_cutover    = false

# ---- Object storage: named stores, referenced by backup and filesystem (§12) ----

[storage.backups]
provider          = "r2"         # "r2" | "s3" | "local" (single-node testing only)
account_id        = "a1b2c3d4e5f6"
bucket            = "anastro-prod-backups"
prefix            = "pg/"
access_key_id     = "secret:storage/backups/access_key_id"
secret_access_key = "secret:storage/backups/secret_access_key"

[storage.workspaces]
provider          = "r2"
account_id        = "a1b2c3d4e5f6"
bucket            = "anastro-prod-workspaces"   # must differ from the backups bucket (§12.1)
access_key_id     = "secret:storage/workspaces/access_key_id"       # control-plane only
secret_access_key = "secret:storage/workspaces/secret_access_key"   # control-plane only
temp_credentials  = { api_token = "secret:storage/workspaces/cf_api_token", max_ttl = "1h" }

# ---- Backups (§7) ----

[backup]
enabled = true
store   = "backups"

[backup.policy]
base_backup    = "daily 03:15"   # UTC; or "weekly sun 03:15"
retain_full    = 7               # number of base backups kept
pitr_window    = "7d"            # WAL retained for point-in-time restore; must be ≤ filesystem.gc.delete_after
encryption_key = "secret:backup/encryption_key"   # client-side, R2 never sees plaintext

[backup.verify]
enabled  = true
schedule = "weekly sun 05:00"    # restore latest backup into a scratch instance and check it

# ---- Workspace filesystem / DWFS (§13) ----

[filesystem]
enabled   = true
store     = "workspaces"
pack_size = { target = "12MiB", max = "16MiB" }

[filesystem.keys]
provider = "builtin"             # the only provider in v1 (§13.13)

[filesystem.leases]
ttl         = "60s"
renew_every = "15s"
pause_after = "30s"              # runner pauses the machine + goes RO if it can't renew (§13.7)

[filesystem.gc]
schedule         = "daily 04:30"
grace            = "24h"         # protects uploaded-but-uncommitted packs
delete_after     = "7d"          # deletion guarantee; also the minimum pack tombstone age (§13.14)
orphan_retention = "30d"

[filesystem.repack]
min_live_ratio = 0.5
small_pack     = { below = "1MiB", older_than = "1d" }

[filesystem.peers]
enabled     = true               # iroh peer transport between runners (§13.8)
hedge_after = "50ms"

# ---- Threads and machines (§6.6, §14, §15) ----

[pidurable]
enabled                   = true
database                  = "builtin"   # or "external" with dsn = "secret:pidurable/dsn"
inline_payload_max        = "8KiB"      # larger payloads go to the payload store
payload_store             = "workspaces"
compacted_event_retention = "30d"
rolled_back_retention     = "7d"        # abandoned branches stay restorable this long
steer_grace               = "5s"        # SIGINT → SIGKILL for interrupt-mode steering

[threads]
default_access = "supervised"           # or "full"
archive_after_settled = "14d"           # once everyone has it settled; "off" never

[machines]                              # §14.2
idle_spin_down        = "15m"           # checkpoint and stop a machine with no activity
destroy_after_archive = "7d"            # machines a thread created, after the thread is archived

[machines.drain]                        # §9.6: before a node reboots
parallel        = 2                     # live moves at a time per draining host
max_pause       = "1s"                  # longest a machine may be paused in a live move
timeout         = "30m"                 # for the whole drain; the rollout halts after it
on_no_capacity  = "wait"                # or "stop": checkpoint and stop what doesn't fit
rebalance       = true                  # after a rollout, even out hosts with live moves

[machines.history]                      # snapshots every machine keeps regardless of threads (§13.11)
keep_last = 50
keep_age  = "30d"

[machines.nix]                          # §14.2: where hosts fetch Nix environments; they build nothing
substituters        = ["https://cache.nixos.org"]
trusted_public_keys = ["cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY="]

# ---- Inference (§17). Accounts themselves are linked at runtime (UI / anastroctl), not here. ----

[inference]
enabled        = true
account_kinds  = ["codex-oauth", "openai-api-key", "anthropic-api-key"]
token_ttl      = { thread = "lease", machine = "lease", personal_max = "24h" }

[inference.policy]
on_limit            = "pause"           # or "fallback" (to a paid account the owner chose)
allow_machine_tokens = false            # opt-in per project to let agents inside machines use the gateway
default_daily_budget = { tokens = "unlimited" }

[ui]
enabled = true                          # opened through a device: anastroctl ui or the apps (§18.2)

[auth]
api_key_max_ttl = "90d"

# ---- Integrations (§19). Installations, connections and bindings are managed in the UI / CLI. ----

[integrations.github]
enabled = true
require_user_access = false

[integrations.onepassword]
enabled     = true
connect_url = ""                        # optional 1Password Connect server instead of 1Password's SDK

[integrations.mcp]
allow_private = false                   # MCP servers at internal addresses (dev clusters only)

[secrets]
unseal     = ["tpm2", "quorum"]  # see §8.4
store      = true                # the cluster secret store (§8.2); secretd runs where the node has secrets/kek
recipients = [                   # who can decrypt the operator bundle (secrets.age)
  "age1qyqszqgpqyqszqgpqyqszqgpqyqszqgpqyqszqgpqyqszqgp5x9a7s",
  "age1yubikey1q2w3e4r5t6y7u8i9o0p",
]

[observability]
otlp_endpoint = "https://otel.example.com:4318"
otlp_headers  = { authorization = "secret:observability/otlp_token" }

[upgrade]
image   = "ghcr.io/example/anastro"
channel = "stable"
auto    = false                  # true = rolling auto-upgrade within maintenance window
window  = "sun 02:00-04:00"
```

### 4.3 `nodes/<name>.toml` (per node)

```toml
# nodes/cp1.toml
[node]
name         = "cp1"
roles        = ["controlplane"]           # or ["controlplane", "worker"] for converged mode, ["worker"] for a worker (§2.3); add "storage" for the in-cluster workspaces store (§12.5)
install_disk = "/dev/disk/by-id/nvme-Samsung_SSD_990_PRO_S6Z1NJ0W123456"

[node.storage]
postgres_disk = "/dev/disk/by-id/nvme-Samsung_SSD_990_PRO_S6Z1NJ0W654321"   # optional

[[node.network.interfaces]]
match     = { mac = "a8:a1:59:12:34:56" }
dhcp      = false
addresses = ["10.10.0.11/24"]
gateway   = "10.10.0.1"
dns       = ["1.1.1.1", "9.9.9.9"]

[node.iroh]
relay_url = "https://relay-1.anastro.example.com"   # this node's fixed home relay (§11.3)

[node.boot]
secure_boot = true

# Only when roles includes "worker"
[node.worker]
max_cpu    = "50%"                        # cap for workloads.slice
max_memory = "60%"
vm_disk    = "/dev/disk/by-id/nvme-…"     # VM rootfs, layer cache, snapshots
taints     = ["controlplane:trusted-only"] # default for converged nodes in clusters with dedicated workers
warm_pools = [{ env = "github:you/envs#python", count = 2 }]
```

### 4.4 Delivering config to a node

| Method | Use |
|---|---|
| `anastroctl cluster apply -n cp1` | Normal path; node in maintenance or running mode |
| ISO with config baked in: `anastroctl image iso --node cp1` | Zero-touch install of a known machine |
| Disk labeled `ANASTROCFG` (USB stick, or a virtual disk) containing `config.json` from `anastroctl cluster config sign -n cp1` | First boot, air-gapped or no network yet |
| Kernel cmdline `anastro.config=https://…` | PXE fleets |

All delivered configs are **signed by an operator key**; nodes reject unsigned or unknown-signer configs outside first-boot maintenance mode.

- **What's signed:** one node's effective config (§4.1), with the time it was issued: Ed25519 over `anastro-config/1\n<issued_at>\n<config TOML>`. A config for one node is refused by every other node.
- **Who's trusted:** the keys in `cluster.operator_keys` of the config the node *currently runs*. A new config can change that list, so rotating a key is an ordinary apply signed by the old one.
- **Replays:** a node refuses a config issued before the one it runs.
- **Where it lives:** the node keeps the last config applied to it on `STATE`.
- **The first config** has nothing on the node to vouch for it, so it vouches for itself: it must be signed by one of the operator keys it lists. A node without a config is in maintenance mode (§3.4) and takes the first one that arrives, over the maintenance API or on an `ANASTROCFG` disk. Anyone who can reach a node in maintenance mode can claim it this way; keep fresh machines on a network you control until they're configured.
- **Operator keys are also admins of the node API.** `machined` admits the running config's `cluster.operator_keys` as iroh peers with the `cluster:admin` role on `anastro/node/1`, and the node's relay lets them through, from the config alone (§11.4). So the node API works before anyone has logged in and while the cluster's database is down: `anastroctl --as-operator …`. `apply` always connects this way, since it needs the key to sign anyway. On the cluster API, `apid` admits the same keys (from `machined`'s signed config, as it changes) only for what a rollout drains nodes with (§9.6): listing nodes and hosts, and cordoning, draining and uncordoning hosts; a hand-written Cedar rule forbids them everything else. Rotating the keys moves this access with them.
- **Deploy keys.** For applying from CI on push without giving CI an operator key. `cluster.deploy_keys` names keys holding a built-in `deploy` role, whose allowlist is fixed in code (`anastro_config::apply::DEPLOY_FIELDS`) and changes only with a release: `[upgrade]` except `image`, `[upgrade.download]`, `[filesystem.gc]`, `[filesystem.repack]`, `[filesystem.leases]`, `[backup.policy]` and `[machines.drain]`. `[observability]` is off the list: its OTLP endpoint receives the `otlp_headers` credentials and everything the cluster reports. A node compares a config signed by a deploy key with the effective config it runs, field by field, and refuses it (403, naming the fields) if anything else changed, or if it names other nodes (`endpoints`); a field new to a deploy section is off the list until it's added on purpose (`deploy_fields_are_reviewed` fails until someone decides). Replay protection is the same as for operator keys, and a first config can't be deploy-signed. Peers trust only operator keys, so a node whose running config a deploy key signed keeps the operator-signed config it was built on beside it (`config.operator.json`) and shows peers that one when it's sealed (§8.4); deploy changes don't touch who the node is, its peers or its secrets. A deploy key is admitted by `machined`, the relay and `apid` from the running config, as the `deploy_key` credential, and may call only `DEPLOY_OPERATIONS`: on the node API, reading the config, version, health and Postgres status, `config_diff`, `apply_config` and `upgrade` (whose release must still be signed by an operator key); on the cluster API, its health and what rollouts drain with (list nodes and hosts; cordon, drain, uncordon, rebalance), within `operator-keys-only-drain-nodes`. **Plan keys** (`cluster.plan_keys`, the `plan_key` credential) may only read: the running config, version, health and Postgres status, and the cluster API's health. `anastroctl cluster apply --dry-run --plan-key <file>` (or `ANASTRO_PLAN_KEY`, the key as hex) diffs each node's running config against the repo locally, since a plan key signs nothing; the node's own checks (signature, secrets, hardware) run at apply. `cluster key deploy` and `cluster key plan` make the keys (`--secret` prints one as hex for CI's secret store); `cluster apply --deploy-key <file>` or `ANASTRO_DEPLOY_KEY` signs with a deploy key; every `--dry-run` says per node whether a deploy key could apply its changes. **Machines are managed by people:** `[machines]`, `[machines.nix]`, `[machines.history]`, guest images and environments, `[threads]`, `[pidurable]` and node files stay with operator keys, because they decide what code runs in machines and which hosts receive their workloads, git tokens and secrets. So do the trust roots, deploy and plan keys included. Talos, for comparison, has no field-level limit: changing machine config takes `os:admin`.
- **Private key files fail closed.** The operator, device, node and host-agent key loader rejects symlinked path components, untrusted group- or world-writable parents, non-regular files, hard links, another user's files, modes broader than `0600`, and content other than exactly 32 bytes. It does not repair a rejected file. To keep a legacy key's public identity, take it offline and first verify its owner, link count, 32-byte length and provenance. Copy those bytes into a newly created mode-`0700` directory owned by the service user, create the destination with mode `0600`, and atomically put it at the configured key path. Do not `chmod` a file in an untrusted directory in place. If provenance is uncertain, rotate the key from a known-good operator machine instead.

### 4.5 Apply semantics

`anastroctl cluster apply` computes a diff and reports, per changed field, how it will take effect:

| Mode | Example fields | Effect |
|---|---|---|
| `live` | `cloudflare.hooks_hostname`, `backup.policy`, `observability`, `upgrade.*`, `filesystem.gc`, `filesystem.repack`, `filesystem.peers`, `filesystem.retention` | Service reload, no disruption |
| `restart` | `postgres.max_connections`, `postgres.memory` | Rolling restart, replicas first, then switchover |
| `reboot` | `node.network`, `node.boot`, disk layout | Requires `--reboot` or next upgrade |
| `immutable` | `cluster.id`, `node.install_disk`, `filesystem.store` / `filesystem.keys.provider` once workspaces exist | Rejected; requires reset, or `anastroctl cluster storage migrate` / key-provider migration |

`--dry-run` shows the plan without applying. Applies across nodes are rolling by default (`--max-unavailable 1`).

`anastroctl cluster apply` first checks every node's config with `ConfigDiff`, which verifies the signature too. If any node would refuse its config, nothing is applied. It then applies node by node, with the Postgres leader last. For a `restart` field in HA mode, the setting goes into Patroni's cluster config, each replica restarts in place, and the leader switches over before restarting. The cluster keeps a primary throughout. A node changes a running service only for fields that service reads; fields no service reads yet are stored for when one does. Without `--reboot`, `reboot` changes are refused. With it, each node with a `reboot` change is drained of its machines first (§9.6), then stores its config, switches the Postgres primary away if it holds it, and reboots into the config; `anastroctl` waits for the node to come back (a new boot ID, every service up, and in HA mode its Postgres running in the cluster) and uncordons it before the next, leader last.

---

## 5. Management API over iroh

### 5.1 Identities

| Principal | Key | Where it lives | Registered by |
|---|---|---|---|
| Control-plane node | iroh ed25519 key, generated on first boot | `STATE` (TPM-sealed) | Bootstrap / join |
| Worker host agent | iroh key, generated on first start | Host's own `STATE` (`/var/lib/anastro-hostagent`) / Keychain | The node it runs on: `machined` signs its endpoint ID with the node's key, and `apid` checks that against the node's endpoint when it registers (§2.3) |
| User device (anastroctl, local MCP) | iroh key, generated by `anastroctl login` | OS keychain or YubiKey | Approved by the user from the UI or another device (§18.3) |
| User (web UI) | The device opening it (`anastroctl ui`, the apps) | Device | Invite or auto-provisioning (§18.3) |

Peers are trusted only by endpoint IDs pinned out of band: the client file (§5.5) for devices, the CA-signed endpoint list for workers (§9.5). Addresses and relay URLs are hints and are never trusted. Each node also keeps an **enrolled-endpoints** list (§11.4) and refuses any other peer right after the TLS handshake.

Iroh authenticates *who*; `apid` and `machined` decide *what*, using cluster, org and project roles plus Cedar policies (§18.5). Machine principals (`node`, `agent`, `runner`) never map to users.

### 5.2 Protocols (ALPNs)

| ALPN | Served by | Purpose |
|---|---|---|
| `anastro/node/1` | `machined` on each node | Node operations (§5.4). Dialed per node. |
| `anastro/api/1` | `apid` on each node | Cluster API over HTTP-on-iroh: machines, filesystems, hosts, capabilities, exec, threads, secrets, events. Any node serves it. |

A node has one iroh identity (§5.1), so one endpoint, owned by `machined`. It serves `anastro/node/1` in process and passes every other ALPN's streams to the service behind it over a Unix socket that only `machined` can reach, prefixed with the peer's endpoint ID. The node API therefore keeps working when `apid` or Postgres is down, which is when it's needed most.
| `anastro/agent/1` | `apid` | Worker agent stream: heartbeats, inventory, assignments, results. |
| `dwfs/1` | `apid` | DWFS control API for runners: leases, head CAS, locations, retain sets, temp credentials (§13.10). |
| `dwfs-key/1` | `keyd` | Lease-bound key unwrap, only with the built-in key provider (§13.13). |
| `iroh-blobs` | Runners (not CP) | DWFS pack sharing between runners (§13.8). Listed for completeness. |
| `anastro/migrate/1` | Host agents (not CP) | A live move's VM state, between the two hosts' Cloud Hypervisors, with the machine's own disk and its workspace's handover (§9.6). Open at the handshake; the target takes a move only from the host the attempt names. |
| `anastro/host/1` | Host agents (not CP) | Commands, terminals and signals in machines. `apid` has no endpoint of its own: it asks `machined` over a local socket (`ANASTRO_HOST_DIAL_SOCKET`, `anastro` group only) to open a stream with the node's key, and `machined` dials only enrolled host agents. Host agents take it only from the control-plane endpoints each heartbeat names. |

`anastro/agent/1` and `anastro/host/1` are described by the Rust types in `crates/agent-proto`, not an OpenAPI document: only Anastro's own processes speak them. `machined` forwards `anastro/agent/1` to `apid` on a socket of its own (`ANASTRO_AGENT_SOCKET`), and admits unenrolled peers to it, as it does `anastro/unseal/1`: registering is what enrolls a host agent, and `apid` serves nothing else to an endpoint that isn't a registered host. A registration carries the node's proof: the node key's signature over `anastro-host-agent:<host endpoint ID>`, checked against the node's endpoint in `auth.nodes` (control-plane nodes) or in the node's signed config (`endpoints`, §4.4; `apid` reads `machined`'s copy). Heartbeats every 5 s report what runs and get back the host's whole desired set and the control-plane endpoints.

### 5.3 API definition: OpenAPI is the contract

Every API Anastro serves (cluster, node, `dwfs/1`, threads and machines) is defined by an **OpenAPI 3.1 document checked into git**, and nothing ships that the document doesn't describe.

- **Server:** Rust, `axum` + `utoipa`. Handlers and request/response types carry `utoipa` annotations, and the documents are generated from them at build time into `api/openapi/{cluster,node,dwfs}.json`.
- **Spec drift is a build failure.** CI regenerates the documents and fails if they differ from the committed ones, so every API change appears as a spec diff in review. `oasdiff` compares against the last release and fails on breaking changes unless they go under a new version prefix (`/v2/...`).
- **Docs:** the Scalar API reference (`utoipa-scalar`) is served at `/api/docs` on every node, behind the same auth. `anastroctl api docs` opens it for any node over iroh.
- **Clients are generated, never hand-written:**
  - TypeScript for the web UI: `openapi-typescript` types plus `openapi-fetch`.
  - Rust for `anastroctl`, host agents and `dwfsd`'s control-plane client: generated from the documents by an in-repo build step that reuses the server's shared type crate. This keeps the server on OpenAPI 3.1 (`utoipa`); generators that only accept 3.0, such as `progenitor`, aren't used.
  - MCP tools: generated from operations tagged `x-mcp: true` (operation ID → tool name, request schema → tool input schema).
- **Authorization is declared in the spec.** Each operation carries `x-roles` (the minimum role at the resource's scope); they compile into Cedar policies (§18.5), enforced by one middleware layer on both transports. An operation without `x-roles` fails the build. Besides roles, `x-roles` accepts `public` (anyone, including unauthenticated callers) and `authenticated` (any signed-in user or service account). An operation with an org or project role (`org:admin`, `project:editor`) also carries `x-resource`, naming the kind of resource it acts on and where its ID is: `{"kind": "machine", "path": "id"}`, or `"query"` / `"body"` (a top-level field of the JSON body) for one the path doesn't name; one without fails the build. The generated Cedar schema and policies are committed under `api/policies/` and drift-checked like the OpenAPI documents.
- **Errors** use RFC 9457 `application/problem+json`.
- **Streaming:** logs, events, exec output and thread events are Server-Sent Events (`text/event-stream`) with event schemas in the spec. Interactive terminals are a WebSocket endpoint documented with an `x-websocket` extension and message schemas, since OpenAPI cannot fully describe WebSockets.
- **Two transports, one router:**
  - **HTTPS** through cloudflared, for the UI and browsers. MCP clients don't use it: Anastro's MCP server is reached from a device over iroh (§18.2).
  - **iroh:** each QUIC bidirectional stream carries an HTTP/1.1 connection served by `hyper` with the same `axum` router; the peer's iroh endpoint ID is injected as the authenticated principal. The ALPN selects the router (node, cluster or `dwfs`).

### 5.4 Node API (`anastro/node/1`)

The `talosctl` equivalent:

```
Version            Health             Services / ServiceRestart
ApplyConfig        GetConfig          ConfigDiff
Upgrade            Rollback           Reboot / Shutdown
Reset(full)
Logs(service, follow)  Dmesg(follow)  Processes  Mounts  Netstat
PacketCapture(iface, filter, duration)
Disks / DiskUsage
PostgresStatus     PostgresSwitchover(target)   PostgresReinit
EtcdMembers        EtcdRemoveMember
BackupStatus       BackupNow          BackupVerifyNow
Bootstrap          Join               Leave
```

It depends on neither Postgres nor `apid`: callers are identified from the identity snapshot `apid` last wrote (§11.4), and its audit events go to the journal.

### 5.5 Discovering nodes: `anastroconfig`

`anastroctl` keeps a client file (like `talosconfig`) at `~/.config/anastro/config.toml`:

```toml
current = "prod"

[contexts.prod]
cluster_id = "c_01JC8Q4M0Z"
nodes = [
  { name = "cp1", node_id = "k51qzi5uqu5dl…a1", relay = "https://relay-1.anastro.example.com", addrs = ["10.10.0.11:7444"] },
  { name = "cp2", node_id = "k51qzi5uqu5dl…b2", relay = "https://relay-2.anastro.example.com", addrs = ["10.10.0.12:7444"] },
  { name = "cp3", node_id = "k51qzi5uqu5dl…c3", relay = "https://relay-3.anastro.example.com", addrs = ["10.10.0.13:7444"] },
]
operator_key = "keychain:anastro/prod"
org         = "acme"                            # optional: the org commands act in (§18.8); else your personal org
```

A control-plane node's address is static: its pinned `node_id` plus its home relay, which is fixed to its own relay (§11.3). No discovery service is involved. `addrs` are optional direct hints; iroh tries them alongside the relay and upgrades to a direct path when it can. Clients need no home relay of their own: they send through the node's relay, and the node answers over the same one.

---

## 6. Built-in Postgres

### 6.1 Layout

- Pinned major version per image release (e.g. PostgreSQL 17). Data in `/var/lib/postgresql/<major>` on `EPHEMERAL` or `postgres_disk`.
- **Single mode (1 node):** plain Postgres managed by `machined`; WAL-G archives if backups are enabled.
- **HA mode (3/5 nodes):** Patroni manages Postgres; etcd (on the same CP nodes, private network only) is Patroni's consensus store.
  - `synchronous = "quorum"`: commit waits for at least one replica (`synchronous_mode: true`, `synchronous_node_count: 1`). No acknowledged write is lost on single-node failure.
  - Automatic failover on primary loss; `machined` exposes switchover for planned maintenance.

### 6.2 How the application connects

- `apid` and `schedd` connect with a libpq multi-host string over the private network:
  `host=cp1,cp2,cp3 port=5432 target_session_attrs=read-write`
  — the driver finds the current primary; no VIP or proxy needed.
- Read-only queries for the UI may use `target_session_attrs=prefer-standby`.
- **Pause/repoint protocol.** Every database client Anastro ships (the Rust `db` crate used by all `anastrod` roles, and the Pi Durable Postgres adapter) obeys control messages from `machined`: *pause writes* (finish in-flight transactions, queue new writes, keep serving reads), *repoint* (reconnect to a new DSN and re-`LISTEN`), and *resume*. Major upgrades (§6.5) use it; so can any future online database move.
  - In the `db` crate every query takes its pool connection through a gate, as a read or as a write. A pause waits for the write connections out to come back (at most 10 s, or it fails and nothing is paused); new writes wait behind it, and fail only if it lasts over 30 s. *Hold* does the same for reads and closes the pool's connections, for the moment the server behind the DSN moves. *Repoint* takes the new DSN, if there is one, closes the connections again and lets reads go on; writes stay paused until *resume*.
  - `apid` takes these requests on a Unix socket beside its API socket (`/run/anastro-apid/control.sock`), one a line: `pause`, `hold`, `repoint [<dsn>]`, `resume`, each answered `ok` or `error: …`. The socket is in a directory only `apid`'s user can open, and `apid` refuses any peer but root, which is `machined`. A pause ends when its connection closes, so a `machined` that dies mid-cutover leaves nothing waiting.
  - Only `apid` has a pool so far. It has no `LISTEN` consumers yet (enrollment polls); when it does, they re-subscribe on repoint and catch up from their cursors (§6.7).
- Credentials come from `secretd` via systemd credentials (§8.6), never environment variables or files on disk.

### 6.3 Tuning

`memory = "auto"` derives `shared_buffers` (25% RAM), `effective_cache_size` (70%), `work_mem`, `maintenance_work_mem` and `max_wal_size` from node RAM and disk. Advanced overrides are allowed under `[postgres.settings]` but validated against an allowlist.

### 6.4 Schema migrations

`apid` owns the schema. Migrations run at startup by whichever instance acquires the migration advisory lock; incompatible migrations require an image release that supports both N and N+1 during rolling upgrades. A migration lint (run in CI and at startup) keeps the schema logical-replication-ready at all times: every table has a primary key, no large objects, no unlogged tables. Entity IDs are **UUIDv7** (time-ordered, generated anywhere); the only sequence is the events table's `bigserial`, which consumer cursors depend on (§6.7).

### 6.5 Major-version upgrades without downtime

Postgres major upgrades are **online**: the API, UI, threads and machines stay up throughout, reads never stop, and writes pause only for a short, bounded cutover window (target under 5 s). If anything goes wrong before cutover, the upgrade aborts and nothing changes; after cutover, a rollback window lets you return to the old version without losing writes.

The method is **blue/green with logical replication**, run by `machined` on the existing control-plane nodes. "Blue" is the running major version N, "green" the new major N+1. An image release that offers a major upgrade ships both versions' binaries (Nix makes this cheap), and keeps the old binaries until the old version's backups age out of `pitr_window`.

```mermaid
sequenceDiagram
    participant Op as anastroctl
    participant MD as machined (all CP nodes)
    participant B as Blue (PG N, Patroni)
    participant G as Green (PG N+1, Patroni)
    participant C as DB clients (apid, schedd, secretd, keyd, agents)
    Op->>MD: postgres upgrade start --to N+1
    MD->>MD: preflight (disk, extensions, schema rules)
    MD->>G: create green cluster on each node (port 5433, own Patroni scope)
    MD->>B: publication for all Anastro schemas
    G->>B: subscribe: initial copy, then stream changes
    MD->>G: build green replicas, base backup to new WAL-G prefix
    Note over B,G: green catches up, per-table verification
    Op->>MD: postgres upgrade cutover (or --auto-cutover)
    MD->>C: pause writes at transaction boundaries
    MD->>B: default_transaction_read_only = on, end stragglers
    MD->>G: wait until applied LSN = blue's final LSN, sync sequences
    MD->>C: repoint to green (multi-host DSN on 5433 → standard port)
    MD->>G: start reverse publication to blue (rollback window)
    MD->>C: resume writes
```

**Phases**

1. **Preflight** (`anastroctl cluster postgres upgrade plan --to 18`):
   - free disk ≥ database size plus headroom on every node (green runs beside blue for a while);
   - every extension in `[postgres] extensions` is available for N+1;
   - schema rules hold: every table has a primary key (logical replication needs a replica identity), no large objects, no unlogged tables. Anastro's migration lint enforces these continuously, so preflight rarely fails;
   - no other cluster operation in progress (OS upgrade, failover, restore).
2. **Build green.** Schema migrations are frozen (the migration advisory lock is held for the duration). Green is created on every control-plane node with its own data directory, port and Patroni scope, from blue's schema. A publication on blue covers all Anastro schemas (`publish_via_partition_root = true` for partitioned tables such as Pi's log); green's initial data comes from the **fast path** where the versions support it: a physical standby is converted into a logical subscriber with `pg_createsubscriber` and upgraded in place with `pg_upgrade`, so nothing is copied twice. Otherwise green's subscription does a full initial copy. Either way it then streams changes. Green's replicas and its first base backup (to a new WAL-G prefix, `pg/<cluster_id>/pg<N+1>/`) are built **before** cutover, so green is fully HA and backed up from its first second as primary.
3. **Verify.** When lag is near zero, `machined` compares row counts per table and checksums of sampled key ranges. `anastroctl cluster postgres upgrade status` shows lag, verification results and the estimated pause.
4. **Cutover.** All database clients are Anastro's own (the Rust `db` crate and the Pi Durable adapter), and all implement a **pause/repoint protocol** (§6.2):
   1. clients finish in-flight transactions and queue new writes; reads continue;
   2. blue is set read-only and any remaining write sessions are ended, so nothing can commit on blue after its final LSN is recorded;
   3. green applies up to that LSN; the events sequence is set on green from blue's value plus a margin (logical replication doesn't carry sequence state, and it's the only sequence);
   4. clients reconnect to green; `LISTEN` consumers re-subscribe and catch up from their event cursors (§6.7), so nothing is missed;
   5. writes resume.

   If green hasn't caught up within `max_write_pause`, cutover **aborts**: blue goes back to read-write, clients resume on blue, and you can retry later. Clients see added latency during the pause, not errors.
5. **Rollback window.** Right after cutover, a reverse publication streams green's changes back into blue. For `rollback_window` (default 24 h), `anastroctl cluster postgres upgrade rollback` runs the same cutover in reverse, with nothing written since lost.
6. **Finish.** `anastroctl cluster postgres upgrade finish` (or automatically after the rollback window) drops the reverse replication, stops blue and reclaims its disk. Point-in-time restores to before the cutover use blue's backups and the old binaries, which the image keeps until those backups expire.

**Correctness.** No acknowledged write is lost: every write committed on blue happened before its final LSN, green applies up to that LSN before any client writes to it, and the DWFS head CAS and checkpoint links (§13.9, §14.3) are ordinary rows carried by replication. Fencing doesn't need to change, because no writer can commit on both sides.

**Single-node clusters** use the same procedure on one node (green runs beside blue on the same disk); the API stays up there too.

**Commands**

```
anastroctl cluster postgres upgrade plan --to 18       # preflight report, estimated duration and pause
anastroctl cluster postgres upgrade start --to 18      # build green, replicate, verify
anastroctl cluster postgres upgrade status
anastroctl cluster postgres upgrade cutover            # or: start --auto-cutover
anastroctl cluster postgres upgrade rollback           # within rollback_window
anastroctl cluster postgres upgrade finish
anastroctl cluster postgres upgrade abort              # any time before cutover
```

What's built so far: single mode, 17 to 18. The image ships both majors' binaries (`ANASTRO_POSTGRES_MAJORS`) and runs Postgres with `wal_level = logical`. `start` checks the plan (no upgrade under way, the binaries, `wal_level`, a primary key on every table, free disk), then freezes `apid`'s migrations, since logical replication carries no DDL: it sets `anastro.migrations = 'frozen'` on each database (`ALTER DATABASE … SET`) and takes the migration lock once, to wait out a migration already running. `apid` reads the setting under that lock; with migrations pending it starts without them and tries again every 15 s, so they run once the upgrade is over. Then it makes green: `initdb` with blue's encoding, locale and checksums into `/var/lib/postgresql/18`, run as the transient `anastro-postgres-other.service` on port 5433 with the image's settings. It's given blue's roles (`pg_dumpall --roles-only`) and each database's schema (`pg_dump --schema-only`, with the new major's tools; its migrations are frozen too), and subscribes to a publication of every table in each (`anastro_upgrade_<db>`). Green archives from the start, under a WAL-G prefix of its own (`<cluster id>/pg18-<started>/wal-g`, one per attempt, so an upgrade tried again after a rollback doesn't clash with the first), through `anastro-walg` with an environment of its own (`walg-other.env`, naming the prefix and port 5433), and `start` takes its first base backup there once it subscribes (`cutover` does, if backups were off then), so green is backed up before it takes a write. `status` shows the tables copied, the lag, and tables whose row counts differ. `cutover` (once every table is copied) pauses `apid`'s writes (§6.2), makes blue read-only and ends its client sessions (`apid` holds its reads for that moment and closes its own, so none is cut off), waits up to 30 s for green's slot to confirm blue's last LSN (or puts blue back and resumes `apid` there), copies the sequences, drops the subscription, and moves `postgresql.service` onto 18: `machined` records the major on `/var` (`postgres.json`) and renders a drop-in that runs the new major's `postgres` with the image's settings, in place of the stock unit's binary and initdb. `apid` holds its reads while no Postgres is on 5432 and repoints once green answers there; its writes resume once green takes them. Blue then runs on 5433, subscribed to green with `copy_data = false` and archiving under its own prefix again; green takes writes only once that subscription exists. `rollback` does the same in reverse (and takes a base backup of blue once `machined` has restarted with it), `finish` drops blue, and `abort` drops green before a cutover; each thaws the migrations of the instance left. `machined` finishes on its own once `postgres.upgrade.rollback_window` (default 24 h) has passed since the cutover, checking every 10 s, and starts the other instance again after a reboot. Each cutover records the major the node leaves, its prefix and the time on `/var` (`postgres.json`), so a restore to a moment before a cutover (§7.4) uses that major's backups and binaries. The single-node VM test upgrades under a stream of writes, finds green's base backup before the cutover and the migrations frozen on both instances (`apid`, restarted with one pending, comes up without running it), rolls back, upgrades again with a 20 s rollback window, which finishes it, reboots, and finds every write Postgres acknowledged; every request it sends through `apid` meanwhile (device approvals, `/healthz`) succeeds, the ones during a cutover after a wait. It then restores to a moment on 17 before the second cutover, and the node runs 17 again. Not yet: the fast path (`pg_createsubscriber` plus `pg_upgrade`).

A Patroni cluster upgrades the same way, with `anastroctl` running each step on every node. Green is a second Patroni cluster beside blue (`patroni-other.service`: Postgres on 5433, its REST API on 8009, its own socket directory), under a scope and data directory named for its WAL-G prefix (`<cluster>-pg18-<started>`, `/var/lib/patroni/pg18-<started>`), not archiving, without the watchdog (one Patroni can hold it) and without `post_bootstrap`. Clusters bootstrap with `wal_level = logical`, and with Patroni ignoring logical slots, which it would otherwise drop as unknown; `plan` checks the first on blue's leader, along with every member running. `start` on the first node freezes `apid`'s migrations on blue, bootstraps green there, which leads it, and gives it blue's roles and schema over the private network, as the superuser, with its migrations frozen too; it subscribes to blue's leader. `start` on each other node (with the first's attempt) joins green, and Patroni copies it from the leader. A cutover (once every table is copied and green runs on every node) takes six steps. Every node pauses `apid`'s writes and holds its reads (`POST /v1/postgres/upgrade/step`, `pause`): every Postgres on it is about to restart. The first node (`cutover`) makes blue's databases read-only (`ALTER DATABASE … SET default_transaction_read_only`, so every member has it, one that takes over included), ends the client sessions on blue's leader, waits up to 30 s for green's slot to confirm its last LSN (or puts blue back, and `anastroctl` resumes every `apid`), copies the sequences, drops the subscription and makes green's databases read-only too. Every node (`move`) records the switch on `/var`, stops both Patronis, and starts them swapped: green on 5432 under `patroni.service`, archiving under its prefix and with the watchdog, then blue on 5433. Once green leads again, a logical slot on its leader keeps every write from then on for blue, and green takes writes (`open`). Every node's `apid` repoints at the cluster's DSN and resumes (`resume`), and `machined` restarts with the database it now runs. Last, blue's leader subscribes to that slot with `copy_data = false` (`follow`). A pause no step comes back for ends after a minute. Reads wait through the cutover, and it takes longer than single mode's: every Patroni restarts, and each cluster elects its leader again. `rollback` runs the same steps the other way, dropping green on every node; `finish` and `abort`, run on every node, drop blue or green there, the first dropping the subscription and the last to stop its cluster dropping its slot and its keys in etcd. Each thaws the migrations of the cluster left, and each node finishes on its own once `rollback_window` has passed. Green archives once it takes writes, and the primary takes its first base backup then. The HA VM test upgrades under a stream of writes through the cluster's DSN and requests through `apid`, sees blue follow green on 5433 and green back up under its prefix, rolls back, upgrades again and finishes; every acknowledged write is there, every node runs 18, and the leader's crash fails over as before. Not yet, in a Patroni cluster: green's archive and base backup before the cutover, restoring to a moment before a cutover, surviving a failover of either cluster while an upgrade is under way (the logical slots are on the leaders, and the subscriptions name them), and moving a cluster bootstrapped with `wal_level = replica` to `logical` for an upgrade (`plan` says what to do).


### 6.6 Threads, machines and Pi Durable data

Pi Durable (§14) keeps its conversations in the built-in Postgres. Three schemas sit next to `dwfs`:

| Schema | Written by | Holds |
|---|---|---|
| `pi` | The Pi Durable sidecar, through a Postgres storage adapter | Pi's own tables (conversations, entries, tasks, submissions, documents), one Pi session per thread family; the session leases; the sidecar's view of each thread |
| `threads` | `apid` | Thread metadata (project, acting-as user, status) and **checkpoint links**: `(thread, entry, machine) → snapshot_id`, where `snapshot_id` is a foreign key to `dwfs.snapshots` |
| `machines` | `apid`, `schedd` | Machines: project, owner, creator, attached thread, state, host, environment, branch, history policy |

`apid` never writes Pi's tables, so Pi's invariants stay Pi's. It reads them (for the UI and for retention) and owns the link table that ties Pi's log to DWFS.

What's built so far: the `machines` schema (migration 0005). `machines.machines` holds each machine's project, owner, creator (user, thread or service account), attached thread (a plain UUID until the threads schema exists), name (unique in its project among machines that exist), state and desired state, a generation bumped on every change to what it should be, host, environment, resources, environment variables, tolerations, address, last activity and timestamps. `machines.hosts` holds each host agent: its node, endpoint, inventory, the node's taints, whether it's cordoned, what it last reported free, its state (`ready`, `unreachable`, `lost`) and last heartbeat. `machines.bash_runs` records bash calls by `(machine, idempotency key)`. Migration 0012 gives each machine its DWFS workspace and the branch it mounts (foreign keys into `dwfs`), makes the attached thread a foreign key into `threads.threads`, and records each committing run's `fs_before`, `fs_after` or why it has none. Migration 0016 records the node whose `apid` runs each bash call (§14.10). Not yet: a history policy per machine (it is per branch, §13.11).

**Why the same database:**
- A checkpoint link and the DWFS branch-head CAS commit in **one transaction**, so a thread's log and its machines' files can never disagree (§14.5).
- Retention is a query, not a publication protocol (§13.11), and the foreign key makes it impossible for a live link to reference a deleted snapshot.
- One backup: point-in-time restore rewinds Pi's log, the links, machines and the filesystem catalog to the same instant.
- The UI reads threads, machines and diffs from one place.

The `dwfs` schema is migration 0006 (§13.9). Its head CAS takes a writer for the link (`dwfs_control::catalog::LinkWriter`), so the link and the CAS commit in one transaction.

**Keeping it lean:**
- Large payloads (model transcripts, tool and command output over `inline_payload_max`) go to the workspaces store under `o/<org>/pd/` as content-addressed blobs, encrypted with a per-org data key from `secretd`. Rows keep the digest and size. Blob GC is two-phase like pack GC.
- Pi gets its own Postgres role, connection pool and statement timeouts.
- `[pidurable] database = "external"` moves Pi to a separate Postgres later; retention then falls back to retain-set publication (§13.11).

What's built so far: migration `0007` creates both schemas. `threads.threads` holds each thread's project, acting-as user, creator, access mode, model and fork origin, with `archived_at`; `threads.checkpoint_links` is keyed `(thread, entry, machine)` and also records the Pi conversation (branch) the call ran on; `threads.tokens` keeps thread tokens' hashes; `threads.allow_rules` holds the projects' "always allow" rules. `machine_id` and `snapshot_id` are plain columns until the `machines` and `dwfs` schemas sit beside them, when they become foreign keys. `pi` has Pi Durable's tables in the layout of its SQLite storage (records as JSON text, so they round-trip byte for byte), each keyed by session: `pi.sessions`, `pi.conversations`, `pi.entries`, `pi.tasks`, `pi.submissions`, `pi.documents`, `pi.document_revisions`, `pi.record_ids`; and the sidecar's own `pi.leases`, `pi.threads` (a thread's session, current conversation and run status, which `apid`'s lists read), `pi.branches` and `pi.commands` (§14.9). The `pi` DDL is in `apid`'s migrations, not the sidecar's, so every schema change goes through the one migrator a major upgrade can hold back (§6.5). Run state lives only in `pi.threads`; `apid` reads it and never writes `pi`. Not yet: the payload store (`inline_payload_max`: every payload is inline), Pi's own Postgres role, pool and statement timeouts (the sidecar uses `apid`'s role), `[pidurable] database = "external"`, and the foreign keys to `machines` and `dwfs`.

### 6.7 Events and notifications

Every state change is also an event row, written in the same transaction as the change:

- `events (id bigserial, type, subject, payload jsonb, created_at)`: the durable record behind the audit log, the UI's live updates and alerting.
- `consumer_offsets (consumer, last_id)`: each consumer (scheduler, alerter, UI stream, …) keeps a cursor.
- `pg_notify` is only a doorbell. Consumers wake on it, or on a few-second fallback timer, and read `WHERE id > last_id` up to a safe watermark (so a slower transaction's lower ID isn't skipped). On reconnect, after a failover or a major-upgrade cutover (§6.5), they simply catch up from their cursor.
- Delivery is at-least-once, so handlers are idempotent.
- Host failure is detected from silence, not from messages: hosts renew a lease with each heartbeat, and a level-triggered reconciler on the `schedd` leader turns expired leases into `HostUnreachable` / `HostLost` events in the same transaction that changes host state.

What's built so far for hosts: a heartbeat renews the host's lease (`last_heartbeat`); `schedd` makes a host silent for 15 s `unreachable` (`host.unreachable`) and one silent for 60 s `lost` (`host.lost`), in the transaction that moves its machines (§14.10). Silence counts only as far as the leading `schedd` watched it: from when it took over, and again from any pass that comes more than 15 s after its last one by the database's clock (the database was down, or the node was frozen, as a dev cluster's VM is while the machine running it sleeps), so hosts that couldn't have reached it meanwhile aren't lost all at once. A host that is placed one of its own machines again after losing it (it was lost, and is the only one with room) finds that machine's lease fenced; it restarts the machine on a new lease, from the workspace's last portable snapshot, rather than holding it paused for a renewal that can't come (§13.7). A heartbeat from a host that wasn't ready is `host.recovered`. `schedd` wakes on the `anastro_events` doorbell or every 2 s. Consumer cursors aren't used yet: its passes are level-triggered over the tables.

---

## 7. Backups to R2

### 7.1 What is backed up

| Data | Mechanism | Frequency |
|---|---|---|
| Postgres (all cluster state) | WAL-G continuous WAL archive + base backups | WAL: continuous (≤60 s `archive_timeout`); base: per `base_backup` |
| Effective configs (rendered, secret refs only) | Uploaded alongside each base backup | Per base backup |
| etcd | **Not backed up** — it only holds Patroni leader state and is rebuilt on restore | — |
| Secrets | **Not in R2 in plaintext.** Encrypted secret rows are inside Postgres; the KEK is not (§8) | — |
| DWFS catalog (leases, heads, snapshots, location index, retain sets) | Part of Postgres, so covered by WAL-G | As above |
| DWFS packs and snapshot objects | **Not copied** — they live in the workspaces store, which is itself the durable source of truth (§13) | — |

Restoring Postgres to time *T* restores the DWFS catalog to *T*. The interplay with GC and runners is specified in §13.14.

### 7.2 Behavior

- Enabled by `[backup] enabled = true`. On the Patroni primary, `machined` configures `archive_command` to WAL-G; on failover the new primary takes over archiving automatically.
- Destination: the store named by `backup.store` (§12). For R2 the endpoint is `https://<account_id>.r2.cloudflarestorage.com`; WAL-G is configured with path-style S3.
- **Client-side encryption** with `backup.encryption_key` (libsodium). R2 holds ciphertext only.
- Retention: keep `retain_full` base backups and all WAL needed for `pitr_window`; WAL-G `delete retain` runs after each base backup.
- The backups store's credentials should be a bucket-scoped token (object read/write on the backups bucket only). They are never given to runners.
- Backups are optional, including on single-node clusters, but a cluster without them shows a persistent `BackupsDisabled` warning in `anastroctl node status` and the UI: with one node, a lost disk loses all cluster state.
- **How it's wired.** Postgres always archives through `anastro-walg`, which runs WAL-G with an environment file that `machined` renders from the node's config and secrets. That makes `backup.*` and `storage.*` changes live (§4.5). With backups off, it drops WAL rather than letting it fill the disk, so turning backups on needs a fresh base backup before point-in-time restore covers anything. `machined` on the primary takes base backups on `base_backup` (`daily HH:MM` or `weekly <day> HH:MM`, UTC); `BackupNow` takes one immediately. Both run `delete retain FULL <retain_full>` afterwards. A database that isn't the one whose backups are in the store (a new cluster's, before it restores) takes no base backups, since retention would delete the old ones (`machined` compares Postgres's system identifiers), and WAL-G refuses to overwrite archived WAL with different contents (`WALG_PREVENT_WAL_OVERWRITE`).
- `backup.encryption_key` holds 32 bytes, hex.

### 7.3 Verification

When `[backup.verify]` is enabled, on schedule a CP node (preferring a replica):
1. Restores the latest base backup + WAL into a scratch Postgres on `EPHEMERAL` (resource-limited).
2. Runs consistency checks: starts cleanly, `amcheck` on core tables, row counts within tolerance of the live cluster, latest event timestamp within `archive_timeout` of the backup point.
3. Emits `BackupVerified` or `BackupVerifyFailed` events; failure alerts.
4. Destroys the scratch instance.

What's built so far: `machined` verifies on `backup.verify.schedule` (default `weekly sun 05:00`, UTC) on the node `anastroctl cluster backup verify` would pick: the first running replica by name, else the primary. **`anastroctl cluster backup verify [-n <node>]`** (`POST /v1/backups/verify`, `cluster:operator`) runs it now. The newest base backup is fetched into a directory beside the data directory (`<pgdata>.verify`, on `/var`: there's no `EPHEMERAL` yet) and started as a transient unit (`anastro-backup-verify`, capped at 1 GiB of memory and a low CPU and I/O weight) with settings of its own: no TCP, a socket in its directory, no archiving (so it never writes to the store), and the archive's WAL replayed to its end. The checks: it recovers and promotes; amcheck finds nothing wrong with any btree index (`bt_index_check`) or table (`verify_heapam`) in any database; every table of `apid`'s database has its live row count, give or take 10% or 100 rows; and its latest event is at most two `archive_timeout`s older than the live database's (both read before restoring). A missing or damaged WAL segment shows up as a restore that ends early, failing the last two. The result is recorded as a `backup.verified` or `backup.verify_failed` event (subject `node:<name>`, payload the result), written to the primary, and the scratch instance is dropped. The single-node VM test verifies, then takes a segment out of the store and sees the restore miss what was written in it; the HA test verifies on a replica. Not yet: alerting on a failed verification.

### 7.4 Restore

```
# New or wiped cluster, point-in-time
anastroctl cluster bootstrap -n cp1 \
  --secrets secrets.age \
  --restore-from r2 \
  --target-time "2026-11-02T13:55:00Z"     # omit for latest
```

`cp1` restores from R2, starts as primary, then `cp2`/`cp3` join and replicate from it. Restore requires only: the git repo, `secrets.age`, and access to the backups bucket. Workspace packs never move; they stay in the workspaces bucket. Restoring with DWFS enabled triggers the fencing and reindex steps in §13.14.

What's built so far: **`anastroctl cluster backup restore -n <node> [--target-time <RFC 3339>]`** (`POST /v1/backups/restore`, `cluster:admin`; an operator key works on a new database that doesn't know any device) replaces the cluster's database, restoring on `<node>`: the newest base backup that finished by the target (or the newest), and the WAL archived after it, replayed with `recovery_target_timeline = 'latest'` and promoted onto the archive's next timeline. Archiving goes on, on the new timeline, so a later restore can still reach any moment on either. In single mode `machined` does it alone: it stops `apid` and Postgres, moves the data directory aside, fetches the backup with WAL-G and starts Postgres with `recovery.signal`, `restore_command` and the target in `postgresql.auto.conf`, dropping those once it's promoted; if recovery stops short (the target is after the archive's end), it puts the old data directory back. A target before a major upgrade's cutover (§6.5) is restored from the backups under the prefix of the major the node ran then, into that major's data directory and with its binaries: the node then runs that major, archiving under its prefix on a new timeline, and the cutovers since are forgotten. A restore waits for an upgrade under way to be finished, rolled back or aborted, and a database restored to a moment one was under way has its migrations thawed and the upgrade's publications dropped. A Patroni cluster takes three steps, which `anastroctl` runs: it **holds** every node (`POST /v1/backups/restore/hold`: `apid` and Patroni stopped, the data directory set aside, and a marker on `/var` that keeps them stopped across reboots and `machined`'s converging); the restoring node, once no peer's Patroni answers, deletes the cluster's keys from etcd and starts Patroni with a custom bootstrap method (`backup-fetch`, then `recovery_conf` with the target), so it bootstraps a new cluster from the backup and leads it, and then goes back to its usual Patroni config; then the others are **released** (`POST /v1/backups/restore/release`) and copy the restored database from it. If the restore fails, the restoring node is held again and `anastroctl` releases every node with `abort`, putting each one's previous database back. `post_bootstrap` creates `apid`'s role and database only where they don't exist, so it runs after a restore too. The single-node VM test restores to a moment between two writes, then replaces the database with an empty one, sees it refuse base backups into the old database's store, and restores the old one into it; the HA test restores the three-node cluster to a moment on a replica, which then leads it, with the other two copying from it. Restoring onto a new cluster is `anastroctl cluster bootstrap --restore-from` (§9.5). Not yet: the DWFS steps.

---

## 8. Secrets

### 8.1 Goals

- No plaintext secrets in TOML, git, environment variables, logs, process args, or R2.
- Normal day-to-day use is three commands: `anastroctl cluster bundle set|ls|rotate`.
- Nodes unseal themselves on reboot without a human.
- Losing every node is recoverable from one encrypted file you keep.

### 8.2 Layers

```mermaid
flowchart TB
    subgraph Operator["Operator side (offline)"]
      BUNDLE["secrets.age<br/>encrypted to age / YubiKey recipients<br/>contains: cluster CA, KEK recovery share,<br/>bootstrap secrets (backups-store creds, backup key, tunnel token)"]
    end
    subgraph Node["Each control-plane node"]
      TPM["TPM2-sealed KEK copy<br/>(STATE partition)"]
      SECD["secretd<br/>KEK in memory only"]
      CREDS["systemd credentials<br/>per service, in tmpfs"]
    end
    subgraph DB["Postgres"]
      ROWS["secrets table<br/>value encrypted with per-secret DEK<br/>DEK wrapped by KEK"]
    end
    BUNDLE -- "bootstrap / recovery" --> SECD
    TPM -- "auto-unseal on boot" --> SECD
    SECD -- "unwrap DEK, decrypt" --> ROWS
    SECD --> CREDS
    CREDS --> SVC["cloudflared · wal-g · postgres · apid"]
```

1. **Operator bundle (`secrets.age`)** — produced by `anastroctl cluster init` (and `cluster bundle init`). Encrypted with [age](https://age-encryption.org) to the recipients in `[secrets] recipients` (age keys, SSH keys, or YubiKeys via `age-plugin-yubikey`). Safe to commit to git. Contains:
   - Cluster root CA (for any internal TLS, e.g. etcd peer certs) and config-signing trust roots
   - KEK recovery material
   - **Bootstrap secrets**: backups-store credentials, backup encryption key, Cloudflare tunnel token — everything needed *before* Postgres exists (see §8.5)
   - **DWFS root key recovery material** (§13.13). Losing it makes every workspace unreadable.
2. **Cluster secret store** — a `secrets` table in Postgres. Each value is encrypted with its own random data key (DEK, XChaCha20-Poly1305); each DEK is wrapped by the cluster **KEK**. Postgres and its backups only ever contain ciphertext.
3. **KEK** — 256-bit key. Held in memory by `secretd`; at rest only as (a) a TPM2-sealed copy on each node's `STATE` partition and (b) recovery material in `secrets.age`.
4. **Consumers** receive decrypted values just-in-time as systemd credentials.

### 8.3 Operator workflow

```
anastroctl gen config --cluster prod            # writes anastro.toml, nodes/*.toml, secrets.age
anastroctl cluster bundle set storage/backups/access_key_id          # prompts (no echo) or reads stdin
anastroctl cluster bundle set cloudflare/tunnel_credentials < ~/.cloudflared/<tunnel_id>.json
anastroctl cluster bundle list                            # names, versions, last-rotated, consumers — never values
anastroctl cluster secret get storage/backups/access_key_id --reveal # cluster:admin or org admin, from a device; audited
anastroctl cluster secret rotate backup/encryption_key  # new version; consumers reloaded; old kept until unused
anastroctl cluster bundle delete old/thing
anastroctl cluster bundle import --sops secrets.sops.toml   # optional: bulk-load from an existing sops file
anastroctl cluster bundle rekey --kek                  # rotate KEK: re-wrap all DEKs, reseal TPM copies, update bundle
anastroctl cluster bundle update                # refresh secrets.age after changing bootstrap secrets or recipients
```

Rules:
- Secret paths are hierarchical (`storage/backups/access_key_id`); `anastro.toml` references them as `"secret:storage/backups/access_key_id"`.
- `anastroctl cluster validate` fails if a referenced secret doesn't exist.
- Every read, write, reveal, and rotate is an audit event.
- Bootstrap-class secrets (`storage/backups/*`, `backup/*`, `cloudflare/*`, `dwfs/root_key`) are automatically mirrored into `secrets.age` by `anastroctl cluster bundle set` (with a reminder to commit the updated bundle).

### 8.4 Unseal on boot

`[secrets] unseal` lists methods tried in order:

| Method | How | When it works |
|---|---|---|
| `tpm2` | `secretd` unseals its local KEK copy with the TPM, bound to Secure Boot PCRs | Normal reboots on unmodified hardware/image |
| `quorum` | Node asks peer CP nodes (over iroh, mutually authenticated) for the KEK; peers release it only to enrolled CP node keys | TPM unavailable or PCRs changed (e.g. firmware update) while ≥1 peer is unsealed |
| `operator` | `anastroctl cluster unseal -n cp1 --secrets secrets.age` | Full-cluster cold start without TPM, or disaster recovery |

A node that cannot unseal stays in a degraded `sealed` state: Postgres may run (replication only), but no secret-consuming service starts, and the node reports `Sealed` in health.

What's built so far (`quorum`, for the file-based secrets of §8.7): `anastroctl cluster apply` signs each node's config together with endpoint IDs from the client file (`anastro-config/2`; `apply --maintenance` takes the node's from its ticket): the node's own and the control-plane nodes', and on a control-plane node every node's, so `apid` can check workers' proofs (§2.3). A node refuses a config pinned to another endpoint than its own. A sealed node whose config names endpoints asks each peer, every 5 seconds, over `anastro/unseal/1`, showing its signed config. The peer sends the secrets that config needs, of those it holds, only if one of its own operator keys signed it, it's for another node in the same cluster's `control_plane`, and it's pinned to the endpoint asking. The operator's signature is what vouches for the key: `anastro/unseal/1` is open to endpoints that aren't enrolled, since a replaced node's new key isn't yet, and serves nothing else. Being open, it serves at most 64 streams at once, each with 10 seconds to send its headers and 30 to take a write. Both sides log it (`sent a sealed peer its secrets`, `unsealed by a peer`). A sealed node takes a config without the secrets it needs (it stays sealed) and starts with it once unsealed. Configs signed without endpoints (`anastroctl cluster config sign`, for `ANASTROCFG` disks) are unpinned, and their nodes wait for `anastroctl cluster unseal`. The HA test brings a node with a new disk and TPM back with `apply -n cp3` alone.

### 8.5 The bootstrap chicken-and-egg

Restoring from R2 needs the backups store's credentials and the backup key, but the cluster secret store lives in the Postgres you're restoring. Resolution: those secrets are **bootstrap-class** and always exist in `secrets.age`.

```mermaid
sequenceDiagram
    actor Op as Operator
    participant N as cp1 (fresh)
    participant R2
    Op->>N: anastroctl cluster bootstrap --secrets secrets.age [--restore-from r2]
    Note over Op: age decrypts locally (YubiKey touch)
    Op->>N: KEK + bootstrap secrets (over iroh, operator-authenticated)
    N->>N: seal KEK to TPM, start secretd
    alt restore
        N->>R2: fetch base backup + WAL (backups-store creds, backup key)
        N->>N: restore Postgres, secrets table back (still KEK-encrypted)
    else new cluster
        N->>N: initdb, create schema, write bootstrap secrets into store
    end
    N->>N: start apid, schedd, cloudflared
    N-->>Op: cluster ready, join cp2 and cp3
```

### 8.6 Delivery to services

- `secretd` writes per-service credentials into systemd's encrypted credential mechanism; services read them from `$CREDENTIALS_DIRECTORY` (tmpfs, readable only by that service).
- `cloudflared` gets only the tunnel's credentials; `wal-g` only the backups-store credentials and the backup key; `schedd` only DB credentials and the workspaces-store root credentials (for GC and repacking); `apid` only DB credentials, API and lease signing keys, and the token used to mint runner temp credentials (§12.3).
- On rotation, `secretd` updates the credential and triggers the consuming unit's reload/restart; rolling across nodes.

### 8.7 What's built so far

- **`secrets.age`** is the config repo's bundle: JSON (path → value) encrypted with age to `[secrets] recipients` (X25519 recipients for now), ASCII-armored so it diffs as a file. `anastroctl cluster bundle init|set|list|delete` edits it; `init` generates the cluster's own Postgres passwords (`postgres/superuser`, `replication`, `rewind`, `anastro`, `restapi`) and the DWFS keys (`dwfs/root_key`, `dwfs/lease_signing_key`: 32 random bytes each, hex) the inference keys (`inference/kek`, `tokens/signing_key`, §17) and the recovery key (`auth/recovery_key`, hex, §18.3), whichever the bundle lacks. The DWFS keys are *wanted* rather than required: `unseal` (and a peer, §8.4) sends them when the bundle has them and the node's filesystem is on, but a node without them isn't sealed; `keyd` doesn't run and the node raises `KeyProviderUnavailable` (§13.13).
- **`anastroctl cluster unseal [-n …]`** decrypts the bundle locally and sends each node, as an operator key over the node API (`PUT /v1/secrets`), exactly the secrets its config (from the repo) needs: every `secret:` reference, plus the Postgres passwords in HA mode. `GET /v1/secrets` reports which a node needs and lacks, never values.
- **On the node**, each secret is sealed with `systemd-creds` (bound to the TPM2 when there is one, plus the host key) under `/var/lib/anastro-node/secrets`, and unsealed on every boot into `/run/anastro-secrets` for `machined` alone. A node whose config needs secrets it doesn't hold is **sealed**: it serves the node API but starts nothing, and reports `secrets` failing in health, until `unseal` completes it.
- **Applying** a config that references secrets a node lacks is refused, naming them; run `unseal` with the new repo first.
- `secret init` also generates `integrations/kek` (`apid`'s, sealing GitHub credentials and queued saves) and `onepassword/kek` (`opd`'s, sealing 1Password service account tokens), wanted like the DWFS root key: `integrations/kek` on every control-plane node, as connectors (remote MCP servers) need it (§19.9), and `onepassword/kek` when 1Password is on (§19.8).
- **Worker-only nodes** need only what `machined` itself reads: the OTLP headers' secrets (§10). Their host agent and `dwfsd` get credentials from the control plane over iroh (leases, §13.13), so a worker holds none of the cluster's secrets, and `unseal` sends it only those.
- **The cluster secret store** (§8.2) is `secrets.secrets` in Postgres (migration 0037): a row per version of a secret, holding its value sealed with a random 256-bit DEK of its own and the DEK wrapped by the KEK, both XChaCha20-Poly1305 with random nonces and associated data naming the path and version, so a row copied to another path or version doesn't open. Each row also names the KEK that wrapped it (8 bytes derived from it), its consumers, and when the secret was created and this version written. A write keeps the version before it, for consumers that haven't reloaded, and drops older ones. The KEK is `secrets/kek` (32 random bytes, hex), which `secret init` generates and `unseal` sends to control-plane nodes as a wanted secret while `[secrets] store` is on (the default); it lives only in the bundle, the nodes' sealed secrets and `secretd`'s memory.
- **`secretd`** (`anastrod secretd`, `crates/secretd`) runs on each control-plane node with the KEK: `machined` starts it with the KEK as a systemd credential, as its own user, in locked memory with no core dumps and no network but the database's (§16.1). It serves the store on `/run/anastro-secretd/secretd.sock` (mode 0660; root and the `anastro-secretd` group, which `apid`'s user is in): list, set, rotate (a value given, or 32 random bytes it generates, which no one sees unless revealed), reveal, read, remove and rekey. Values are sealed and opened only in `secretd`; no DEK leaves it. Each write, read and reveal is an event (`secret.set`, `secret.rotated`, `secret.removed`, `secret.read`, `secret.revealed`, `secret.rekeyed`; subject `secret:<path>`, with `by`), recorded before a value is handed over; `apid` names its caller in `x-anastro-by`, and other callers are recorded by the uid they connect as. A node with the KEK whose `secretd` isn't active raises `SecretStoreUnavailable`; without the KEK the store is off and nothing waits on it.
- **The cluster API** serves it to `cluster:admin` (`GET|PUT|DELETE /v1/cluster/secrets`, `POST /v1/cluster/secrets/{rotate,reveal,rekey}`), passing each request to `secretd` on its node. A reveal also needs a device key (§18.2); API keys never reveal. The events show in `GET /v1/cluster/audit`. On the CLI the store is **`anastroctl cluster secret set|ls|get [--reveal]|rotate [--value]|rm`**, beside the bundle's `cluster bundle set|list|delete`, which edit `secrets.age` as before: the bundle still holds everything nodes need before Postgres exists, and retains its bootstrap-class keys. Named service consumers receive store credentials and restart in a rolling order after rotation; bootstrap-class secrets are not mirrored between the two.
- **Store consumers** receive non-bootstrap store secrets as systemd credentials. A configured credential keeps its existing ID, so the consumer reads the rotated value from its usual path; additional credentials are named `store-<path with / replaced by .>`. `machined` polls versions, delivers owner-only files, restarts changed consumers and removes credentials after unbinding. A database claim serializes node reloads and expires after a crash; failed reloads retry without advancing the local version marker. Bootstrap keys remain in the bundle workflow.
- **`anastroctl cluster bundle rekey --kek`** rotates the KEK: it writes a new `secrets/kek` into the bundle with the old one as `secrets/kek_previous`, sends both with `unseal`, and waits for each control-plane node's `secretd` to come back holding both and re-wrap every DEK the old KEK wrapped (each row changes only if it's still the old KEK's, so nodes can run at once). Once every node is on the new KEK and no row is under another, it drops `secrets/kek_previous` from the bundle and the nodes (`PUT /v1/secrets` takes a `remove` list of secrets the config doesn't need). Run again after a failure, it goes on with the rekey the bundle shows started.
- **Per-service credentials** (§8.6): `apid`, `schedd` and the agents sidecar get their secrets (the database password, the inference, DWFS and integration keys, the workspaces store's root credentials) as systemd credentials, as `keyd`, `opd` and `secretd` do: each unit's drop-in loads them with `LoadCredential=` from the node's root-only tmpfs into its own `$CREDENTIALS_DIRECTORY`, and nothing is rendered under `/run/anastro` for a service's group to read. The drop-in (root's alone) carries a digest of the values, so a new value from `unseal` restarts the units that use it, without an apply.
- Not yet: the TPM-sealed KEK copy and its own unseal (the KEK is a sealed secret like the others, §8.4), `secret import --sops` and `secrets bundle update`, YubiKey and SSH recipients. Still rendered as files or environment: Patroni's passwords (`patroni.env`, which Patroni reads from its environment), WAL-G's credentials (its env directory, read by Postgres's archive command). `apid` and `schedd` share a user, so each can read the other's credentials.

### 8.8 Workload secrets are not stored here

The internal store holds only the cluster's own credentials and integration tokens: storage keys, the tunnel token, signing keys, the GitHub App private key, inference account credentials, and 1Password service account tokens. Secrets for projects and agents always come from 1Password (§19.4), resolved per run and never persisted on workers beyond the machine's lifetime.
---

## 9. Lifecycle

### 9.1 Bootstrap a 3-node cluster

```
anastroctl gen config --cluster prod --nodes cp1,cp2,cp3   # 1. generate config + secrets.age
$EDITOR anastro.toml nodes/*.toml                         # 2. fill in hostnames, disks, R2 buckets
anastroctl cluster bundle set storage/backups/access_key_id                    # 3. set bootstrap secrets (stored in secrets.age
anastroctl cluster bundle set storage/backups/secret_access_key                #    until the cluster store exists)
anastroctl cluster bundle set cloudflare/tunnel_credentials
anastroctl cluster bundle set storage/workspaces/access_key_id    #    workspaces-store secrets are not bootstrap-class;
anastroctl cluster bundle set storage/workspaces/secret_access_key #   they move into the cluster store at bootstrap
anastroctl cluster bundle set storage/workspaces/cf_api_token
anastroctl cluster storage test backups && anastroctl cluster storage test workspaces
anastroctl cluster validate                                        # 4. check everything
anastroctl image iso --out anastro.iso                      # 5. boot all three nodes from the ISO
anastroctl cluster apply -n cp1 --maintenance <ticket>            # 6. install, once per node (scan console QR for the ticket)
anastroctl cluster bootstrap -n cp1 --secrets secrets.age          # 7. initialize cluster on cp1
                                                        # 8. cp2, cp3 join automatically (same cluster.id,
                                                        #    authorized by cp1), replicate, unseal via quorum
anastroctl node status                                          # 9. all green
```

### 9.2 Single-node converged test cluster

The smallest useful deployment: one machine running the control plane, Postgres, and microVMs.

```toml
# anastro.toml (relevant parts)
[cluster]
name          = "test"
control_plane = ["node1"]

[postgres]
mode = "single"

[backup]
enabled = false          # recommended true even for test once R2 is set up

[cloudflare]
enabled = false          # optional; iroh API works without it

[storage.workspaces]
provider = "local"       # packs on this node's disk; swap to R2 later with `anastroctl cluster storage migrate`
path     = "/var/lib/anastro-objects/workspaces"

[filesystem]
enabled = true
store   = "workspaces"

[filesystem.keys]
provider = "builtin"
```

```toml
# nodes/node1.toml
[node]
name         = "node1"
roles        = ["controlplane", "worker"]
install_disk = "/dev/disk/by-id/nvme-…"

[node.worker]
max_cpu    = "75%"
max_memory = "70%"
# vm_disk optional in single-node mode; defaults to a quota'd directory on EPHEMERAL
```

```
anastroctl cluster init test --node node1     # a converged single node
anastroctl image iso --node node1 --out node1.iso   # config baked in
# boot node1 from the ISO (or a VM with nested virtualization for a first try)
anastroctl cluster bootstrap -n node1 --secrets secrets.age
anastroctl node status
anastroctl machine create --os linux --nix github:you/envs#python
anastroctl machine exec <m_id> "python3 --version"        # returns output + fs_after (a DWFS snapshot id)
anastroctl cluster fs mount <fs_after> ~/Workspaces/test  # optional: browse it from your own Mac
```

Growing it later: add two more control-plane nodes (Postgres switches to HA via `mode = "auto"`), then either keep all three converged or add dedicated workers and drop `worker` from the CP nodes' roles with a rolling `anastroctl cluster apply`.

### 9.3 Upgrades (A/B with automatic rollback)

```mermaid
sequenceDiagram
    participant Op as anastroctl
    participant N as Node (replica first)
    Op->>N: drain (§9.6): cordon, live-move running machines away
    Op->>N: Upgrade(image v1.5.0)
    N->>N: verify cosign signature
    N->>N: write UKI to inactive slot, set boot-once + boot counter (3 tries)
    N->>N: if Postgres primary → switchover to a replica
    N->>N: reboot into new slot
    N->>N: health: services up, Postgres replicating, etcd member healthy, unsealed
    alt healthy within 10 min
        N->>N: mark slot good (bless boot entry)
        N-->>Op: done
        Op->>N: uncordon once its host agent is back → next node
    else unhealthy / boot fails
        N->>N: boot counter exhausted → previous slot
        N-->>Op: rolled back, rollout halted
    end
```

`anastroctl cluster upgrade --all` upgrades replicas first and the current Postgres primary last (after a switchover), one node at a time, halting on the first failure.

What's built so far:

- **Slots.** A slot is a store partition and its hash partition. The image's are slot A. On first boot the initrd grows the store to `slotSize` and adds an empty slot B (both partitions labeled `_empty`) after it, before `/var`.
- **A release** is a directory holding `anastro_<ver>.efi`, `anastro_<ver>_<uuid>.store.raw` and `anastro_<ver>_<uuid>.verity.raw` (the slot's two partitions, named with the UUIDs their partitions take), `ANASTRO-SECURITY.json`, `SHA256SUMS` and `SHA256SUMS.sig`. Nix produces an `UNSIGNED-SIGNING-INPUT` staging directory only after evaluation sees the public Secure Boot and PCR key material. `system.build.secureBootSign` takes the private db and PCR keys at runtime, adds the Authenticode and PCR 11 epoch signatures, removes the refusal marker, reads version, epoch, and generation back from the signed UKI's measured `.osrel`, writes canonical compact format 3 `ANASTRO-SECURITY.json`, and recomputes the sums. The UKI fields and metadata contain `epoch` in `1..=256` and `generation` in `1..=9223372036854775807`; the tuple orders releases lexicographically, so generation may reset only at a higher epoch. `anastroctl cluster release sign <dir> --secure-boot-certificate <db.crt> --pcr-public-key <pcr.pem>` rejects missing, zero, overflowing, duplicate, unknown, or noncanonical metadata, then parses the PE image and independently verifies its architecture, Authenticode signature, exact configured certificate, every manifest hash, and the exact UKI section contract. It requires the authenticated `.osrel` tuple to equal the metadata, requested release path, and UKI filename. It recomputes every PCR 11 boot-phase policy from the admitted `.linux` and the other measured sections with the pinned systemd 262 semantics before accepting `.pcrsig`; see `docs/pcr-policy.md` for the exact field syntax. Node admission repeats those checks against the certificate and PCR key built into the production image. Both paths reject duplicate manifest names. The explicit `developmentRelease` output instead contains `DEVELOPMENT-ONLY-UNSIGNED`; the operator signer refuses both markers. Operators allocate every public release a new generation; arbitrary version strings remain labels. Operator-key rotation continues the sequence. PCR-key rotation requires reinstalling the trust lineage.
- **`POST /v1/upgrade {url, version}`** (node API, `cluster:admin`) downloads the release to an unpublished private directory, refusing it unless `SHA256SUMS.sig` checks out, every file matches `SHA256SUMS`, and `ANASTRO-SECURITY.json` binds that UKI hash to Secure Boot, PCRs 7 and 11, and every epoch policy reference through the release's epoch. Before it publishes a file or invokes sysupdate, it requires the candidate tuple to be strictly greater than both `/etc/anastro/production-image`, immutable in the running Nix store, and `/var/lib/anastro-node/release-floor.json`, the highest healthy, blessed release. Equal tuples are replays even when artifacts differ. It then writes the checked store and hash partitions into the inactive slot, labels them `anastro_<ver>` and `anastro_<ver>_verity`, and puts the UKI on the ESP as `anastro_<ver>+3-0.efi`. It switches the Postgres primary away if this node holds it and reboots.
- **Blessing.** systemd-boot boots the newest entry with tries left. Before `machined` can mark a production image healthy, `anastro-image-security` checks that firmware enabled Secure Boot, the UKI carries a signature for the image's PCR 11 epoch reference, and `/var` has exactly one TPM token bound to PCR 7 plus PCR 11 under that reference. `GET /v1/health` reports `image-security` when this check fails. After `anastro-healthy` lets `boot-complete.target` run and `systemd-bless-boot` succeeds, `anastro-release-floor` binds the immutable tuple and version to the booted UKI's SHA-256 digest. It writes root-owned mode 0600 state through no-follow directory descriptors, an exclusive lock, a bounded temporary file, file fsync, atomic rename, and directory fsync. Corrupt state, symlinks, hard links, unsafe ownership or mode, and stale boots fail closed. Crashes before blessing leave the old floor; crashes after blessing retry the idempotent write on every later boot. Only then does `anastro-var-epoch` reseal `/var`.
- **Downgrades.** Admission uses the immutable running image even when mutable floor state is missing or restored from an older backup. A new or wiped node establishes its floor from its installed image. The persistent floor is on mutable disk because Anastro has no TPM NV anti-rollback store: lower-privilege tampering fails closed, while root, physical rollback of both image and `/var`, and deliberate reinstall with an older image remain outside the boundary. Independently, once a node blesses a later epoch, `/var` is sealed so no UKI of an earlier epoch opens it.
- **Migration.** Reinstall PCR7-only nodes from a signed production installer. In-place enrollment would require trusting a boot that lacks the image binding this change establishes, so health and the epoch service refuse it. Reinstalling a control-plane replica restores its data from peers and backups; replace nodes one at a time and keep quorum.
- **`anastroctl cluster upgrade --url … --version …`** rolls node by node, leader last, skipping nodes that already run the version. It drains each node before asking it to upgrade (§9.6), so a drain that halts the rollout leaves nothing written to the inactive slot, waits for it to come back on a completed boot, uncordons it, and stops if it came back on the old version.
- **Not yet:** OCI distribution and cosign, and `--all`'s automatic discovery of the latest release.

### 9.4 Replace a dead node

```
anastroctl cluster etcd remove-member cp2        # if it won't come back
anastroctl node reset -n cp2 --full --yes     # or: boot fresh hardware from the ISO
anastroctl node inspect <ticket>                    # new hardware: disk IDs and MACs for nodes/cp2.toml
anastroctl cluster apply -n cp2 --maintenance <ticket>     # same nodes/cp2.toml
```

The node rejoins, Patroni re-seeds it from the primary, and it unseals via quorum.

What's built so far: a node whose etcd data is gone (`/var/lib/etcd/member` missing: a new disk, or new hardware under its name) asks its peers before etcd first starts. If one's member is healthy (the cluster has quorum), `machined` removes the member that last ran at this node's peer URL (one that published client URLs: it can't come back, its data is gone), adds the node as a new member, and starts etcd with `ETCD_INITIAL_CLUSTER_STATE=existing` and the cluster's current members (`/run/anastro/etcd-join.env`); a member that never ran (added, or in the initial cluster while the other two formed it) is joined as it is. etcd refuses a membership change for a few seconds after another, and while the dead member's connections haven't timed out yet; `machined` tries again every 2 seconds until it takes (and systemd never stops restarting `machined`). With no healthy peer, it's the cluster's first start, and etcd bootstraps it as before. Patroni, finding no data directory, copies the database from the leader. **`anastroctl cluster etcd members`** (`GET /v1/etcd/members`) lists the members; **`anastroctl cluster etcd remove-member <name>`** (`DELETE /v1/etcd/members/{name}`, `cluster:admin`) removes a node's member through another node, and refuses while that member's etcd answers. The new node gets its secrets from its peers once the operator applies it a config pinned to its new key (`anastroctl cluster apply -n <node>`, §8.4). The HA test gives cp3 an empty disk and a new TPM, unseals it, and sees it replace its etcd member, take the current config, and replicate.

**`anastroctl node reset -n <node> --yes`** (`POST /v1/reset`, `cluster:admin`; it connects with the operator key, as `apply` does) makes a node forget its cluster and reboot into maintenance mode. Without `--yes` it only says what it would erase. It drains the node first (§9.6; `--allow-stop` as for a rollout), and the node stays cordoned while it's away: `anastroctl cluster host uncordon <node>` once it's back. In HA mode the node first refuses if the other etcd members, as its own etcd or a peer's lists them, wouldn't keep quorum without it, and hands off the Postgres primary if it holds it; `--force` resets it even when either fails. It stops its services, all but the relay (the reply may go out through it), and erases what `/var` holds of the cluster: everything in `/var/lib/anastro-node` but the node's key (the config, sealed secrets, Postgres major and upgrade state), the unsealed secrets in `/run/anastro-secrets`, the etcd, Patroni and Postgres data, what `apid` keeps (`/var/lib/anastro`, the enrolled endpoints, the bootstrap admin file), and `local` stores' objects. It keeps the machine ID and systemd-creds' host key. It comes back as the same endpoint, prints its ticket, and waits for `anastroctl cluster apply -n <node> --maintenance <ticket>`; until a config arrives that way it ignores `ANASTROCFG` disks (a `reset` marker in `/var/lib/anastro-node`), since one still attached holds the config it was told to forget. Its etcd member stays in the cluster while it's away, so it still counts towards quorum; `anastroctl cluster etcd remove-member` removes it if the node won't be back. In HA mode it then rejoins as a replaced node does: `apply --maintenance` pins the config to its endpoint, so its peers unseal it, `machined` replaces its etcd member, and Patroni copies the database from the leader. **`--full`** deletes the key too, and `/var` with it: `cryptsetup erase` destroys `/var`'s LUKS key slots, so nothing on it can be read again, and its partition is dropped from the partition table (`sfdisk --delete`; the running system keeps the volume open until it reboots), so the next boot is a first boot for `/var`: systemd-repart makes it again, its key sealed to the TPM, with a new machine ID, and the node comes back as a new endpoint, taking an `ANASTROCFG` disk if one is attached, as a new machine would. That is the image's own first boot, which every node goes through, rather than systemd's factory reset (`FactoryReset=` partitions and the `FactoryResetRequest` EFI variable), which the booted system must mark complete, or every boot resets again. A `/var` that isn't an encrypted partition of its own (the installer's, a development VM's) stays. The HA test resets a replica, brings it back from its own console with the ticket it prints (with no config it has no address on the cluster's network, which has no DHCP), and sees its peers unseal it, its etcd member replaced, and it replicate; the single-node test resets its node with `--full`, sees `/var` made again with another LUKS volume and machine ID, and brings it back to a new database.

### 9.5 Lose everything

Boot new hardware from the ISO, then `anastroctl cluster bootstrap --restore-from r2 --secrets secrets.age` (§7.4). Workers reconnect automatically: their configs point at CP iroh node IDs — if new hardware has new node IDs, re-issue the cluster endpoint list via `anastroctl cluster host reconfigure --all` (workers accept it because it's signed by the cluster CA in `secrets.age`).

What's built so far: **`anastroctl cluster bootstrap [--restore-from <store> [--target-time <RFC 3339>] [-n <node>]]`** brings up every node in the client file's context from the config repo, connecting with the operator key. It sends each node that isn't sealed the secrets its config needs (as `unseal` does), applies every node its config, pinned to the context's endpoints (§8.4; a sealed node stores it and starts with it), sends the sealed nodes their secrets, and waits, up to 15 minutes, until no node's `GET /v1/health` lists anything failing. A node one of its peers unseals meanwhile is left as it is. The secrets come from the repo's `secrets.age`, decrypted with `--identity`, so there's no `--secrets`. Nodes in maintenance mode get their first config from `apply --maintenance` beforehand, and changes that need a reboot are refused, as `apply` refuses them. With `--restore-from`, the store must be the repo's `backup.store`, with backups on: a cluster restores from the store it backs up to, and goes on archiving there. Once the new cluster is healthy, Patroni has created an empty database, which takes no base backups because the store holds another database's (§7.2). `bootstrap` checks that the store holds base backups and that they belong to another database than the cluster's (`GET /v1/backups` reports this as `other_database`; a cluster whose own backups they are goes back to a moment with `backup restore`). It then runs `backup restore` on `-n <node>` (default: the first node in the context), which leads the restored cluster, waits for every node again, and takes a base backup. The HA VM test wipes all three nodes' disks and TPMs, boots them from their seed configs (backups off, sealed), and runs `bootstrap --restore-from backups -n cp2` from the S3 node. What was written before is back on every node, `cp2` leads, base backups go on, and a second `bootstrap --restore-from` finds nothing to restore. Workers learn new control-plane endpoints the way every node learns its config: `anastroctl cluster apply` (or `bootstrap`) signs each worker's config with the control-plane nodes' endpoints from the client file, and its host agent registers with them (§2.3); there's no separate `anastroctl cluster host reconfigure`, and no cluster CA. A restored database's secret store opens with the KEK in the repo's bundle, which `bootstrap` sends as `unseal` does (§8.7). Not yet: restoring on the first boot without creating an empty database first.

### 9.6 Draining a node: machines keep running

A rolling upgrade or reboot never stops a machine. The pattern is a Kubernetes node drain (cordon, evict, reboot, uncordon) with KubeVirt's `LiveMigrate` eviction: a machine isn't evicted, it **live-moves**, with its memory, processes, open files and page cache, to another host, and is paused there only for the final copy (`max_pause`, 1 s by default; Cloud Hypervisor aims for 300 ms).

**Sequence**, for each node `anastroctl cluster apply --reboot`, `upgrade` or `reset` takes down, and for `anastroctl cluster host drain <host>` on a worker:

1. **Capacity check.** `schedd` places every running machine on the node on another host in its migration group (below), within that host's `max_cpu`/`max_memory`. If they don't all fit, `on_no_capacity` decides: `wait` (the default) holds the drain until they do (machines elsewhere spin down, or a host is added), up to `timeout`; `stop` checkpoints and stops the ones that don't fit, which resume on next use (§14.2). The rollout reports which machines it's waiting on or stopping.
2. **Cordon.** The host gets the taint `draining:NoSchedule`: no new machine lands on it, and no stopped machine resumes on it.
3. **Live-move** each running machine, `parallel` at a time (§13.7, "Live move"). A move that fails is cancelled with the machine still running on the source, and tried once more on another target; a machine that can't be moved holds the drain like `wait`, then halts the rollout: nothing is stopped without `on_no_capacity = "stop"` or `--allow-stop`.
4. **Reboot**, once the host runs no machines: the node's checks before a reboot (etcd quorum, Postgres switchover; §9.3) and the reboot itself.
5. **Uncordon** when the node is healthy again (§9.3's health checks, and the host agent registered), before the next node is drained.
6. **Rebalance**, after the last node, with `rebalance`: `schedd` live-moves machines, `parallel` at a time per host, while a move leaves the hosts more even, so six equal machines on three equal hosts end two apiece. A host's load is what placement spreads by (§2.3): the memory of the machines that run on it or are on their way to it, as a share of its own memory. How even the hosts are is the sum of each one's memory times its load squared; every move lowers it, so a rebalance never moves machines back and forth. Machines live-move only within their migration group, so it's weighed per group. A rebalance runs only when asked for: by a rollout here, or by `anastroctl cluster host rebalance`. Not after each node, which would move machines back and forth; idle spin-down and resume (§14.2) spread the rest.

**What a live move keeps, and what it doesn't**

| | Across a live move |
|---|---|
| Processes, memory, page cache, open files, locks | Kept: the guest doesn't notice beyond the pause |
| A running `bash` call, terminals, port forwards | Kept: the guest agent holds each command and terminal session by ID and buffers its output; the host agent's vsock connections reset in the move and reconnect from the new host, resuming each stream at its last offset. A command is never re-run (§14.10). |
| The machine's address and inbound traffic | Kept: the address is the machine's, not the host's; the new host routes it and announces it (virtio-net `GUEST_ANNOUNCE`), and inbound paths (previews, ingress, terminals) reach the machine through `apid` and the host agent by machine ID, not by host |
| The workspace and its RW lease | Kept: `dwfsd`'s state moves with the machine, and the lease moves with an epoch bump (§13.7) |
| The guest's own outbound TCP connections | **Reset:** the old host's NAT state doesn't move. Retrying clients (git, package managers, the model APIs) carry on. Keeping them needs an egress path that doesn't change host (an egress gateway); not in v1 (§21). |

**Migration groups.** Cloud Hypervisor passes the host's CPU features to the guest, so a machine moves only between hosts that report the same CPU model and feature set (the host agent reports it in its inventory) and the same architecture. Each such set is a migration group; capacity is checked per group.

**Versions.** Cloud Hypervisor accepts migrations from its two previous versions and never from a newer one. So a machine never moves to a host with an older Cloud Hypervisor than its own, and during a rollout `schedd` prefers targets already on the new version, so each machine moves forward once. A release may not move Cloud Hypervisor more than two versions past the release it upgrades from (a build-time check against the previous release), and a VM test live-moves a machine from the previous release to the new one (§16.3).

**Transport.** The source host agent connects its Cloud Hypervisor (`send-migration`, over a local Unix socket) to the target's (`receive-migration`) over iroh (`anastro/migrate/1`, between the two host agents' keys, which `schedd` names in the move), so the VM state is encrypted and authenticated without a separate TLS setup.

**Single-node clusters** have no other host, so each running machine is paused and saved (Cloud Hypervisor `snapshot`, its memory to `vm_disk`) before the reboot and restored after it, on the same host. Its processes survive; it's paused for the reboot, and its connections may time out in that time.

**Mac hosts** aren't live-moved (Virtualization.framework's saved state restores only on the Mac that saved it): draining a Mac host moves its machines gracefully (§13.7), each paused for its checkpoint and remount.

What's built of the drain: the cordon, and drains that live-move machines (§13.7, "Live move"). `anastroctl cluster host cordon <host>` (`POST /v1/hosts/{host}/cordon`, `cluster:operator`) gives a host `draining:NoSchedule`, which no machine tolerates, and `uncordon` takes it away; `[machines.drain]` is in the config, and `schedd` takes `parallel`, `max_pause` and `on_no_capacity` from it. `anastroctl cluster host drain <host>` (`POST /v1/hosts/{host}/drain`, `cluster:operator`, idempotent: each call reports what's left) cordons the host and asks a move of each machine it runs, live (`--graceful`: checkpointed, stopped and booted elsewhere); the CLI waits until none is left (`--no-wait`, `--timeout`). Capacity comes first, as step 1's `wait`: a machine keeps running on the host until `schedd` finds another host it fits on (its tolerations and the caps, as for any placement, and for a live move the host's migration group and a Cloud Hypervisor no older than its own and at most two versions newer), so a drain without room stops nothing; it waits without a `timeout`. Live moves go `parallel` at a time off each host. One that fails is cancelled with the machine still running on the source, and tried once more, on another host if there is one; then the move gives up and holds the drain, reported as unmovable with why, and stops nothing: with `--allow-stop` (or `on_no_capacity = "stop"`, for a cordoned host's machines) it moves gracefully instead, and a machine no host has room for is stopped, to resume on next use (§14.2). A machine without a workspace can't move (its files are only on its host) and holds the drain. Host agents report a migration group (a hash of the CPU model and feature flags the host passes to guests, with its architecture) and their Cloud Hypervisor version. A machine's address is its own (a slot unique in the cluster, the same on every host), its tap is named after it and every host's bridge has the same MAC, so a live move keeps its address and its guest's ARP entry for the gateway. `just kvm-e2e` drains the converged node of the lane's machine onto the worker-only one, live, a process in it counting on (§16.3). A running bash call and an open terminal go on across a live move, from the new host (§13.7).

Worker removal is `anastroctl cluster host remove <host>` (`DELETE /v1/hosts/{host}`, `cluster:admin`). It requires a cordon, no active machines or moves involving the worker, and no live filesystem leases. `--detach-stopped` explicitly permits detaching stopped DWFS machines so they can resume elsewhere; machines with local disks still block removal. Removal transactionally revokes filesystem grants and agent enrollment. Old signed configuration cannot register the worker again until an admin runs `cluster host admit <node>`. Removing a converged worker preserves its control-plane node, etcd and Patroni membership. Fleet provides cordon, drain and confirmed worker removal with the same permissions and safeguards.

Rollouts drain too. `anastroctl cluster apply --reboot` (for each node with a `reboot` change), `upgrade` and `reset` drain a node before they ask it to reboot, one node at a time, and go on to the next only once the one before is uncordoned. They connect with the operator key, which `apid` admits for this (§4.4). The node's own config says whether it has the worker role and gives `[machines.drain] timeout`. A node without the role, or without a registered host, isn't drained. Neither is the cluster's only node, whose machines have nowhere to move: the client file lists one node, or the cluster knows one node and host. They're saved instead. When the system goes down (a reboot or power-off, not a restart of the service), the host agent pauses each running machine and saves it with Cloud Hypervisor's `snapshot` into its directory on `vm_disk`: its memory and its devices' state, `virtiofsd`'s with them. It then checkpoints and unmounts the machine's workspace; the machines' units and `dwfsd` stop only after the host agent. Once the host is back, it restores each machine the control plane still wants running, rather than booting it: the same VM, with its processes, open files and page cache, paused for the reboot. It restores only what the same guest image and Cloud Hypervisor version saved, for a spec that needs no restart. Otherwise, or if the restore fails, the machine boots from its own disk and its workspace's last checkpoint. A saved machine is restored at most once, and its saved state is dropped if it's stopped first. A cluster's only host is never lost, however long it's away: its machines wait for it, rather than going pending and losing their disks. The drain is the one `hosts drain` asks for, live, with `--allow-stop` if the rollout has it, and it reports each machine as it moves or what it waits for. If the host still runs machines when `timeout` is up, the rollout stops before rebooting the node and names each machine left and what holds it; the node stays cordoned. A node that refuses the reboot (etcd quorum, a release that won't verify), or turns out to need none, is uncordoned right away. Once a rebooted node passes §9.3's checks, the rollout waits for a heartbeat from its host agent newer than the first one it sees, and uncordons it. A node that doesn't come back stays cordoned, and so does a reset one, which comes back only with `apply --maintenance`. After the last node, a rollout that drained any asks for a rebalance (below) if the last drained node's config has `rebalance`, and waits for it up to `timeout`; one that fails or runs out of time is a warning, not a failed rollout. Among the hosts that can take a live move, `schedd` picks the newest Cloud Hypervisor first, so in a rollout that moves Cloud Hypervisor forward a machine goes to a host already on the new version. The tests drive a rollout's drain against `apid`, `schedd`'s passes and fake hosts. The node reboots only once its machines run elsewhere, moved live, and is uncordoned once its host agent registers again. A drain with no room halts the rollout at `timeout` with the machine named, and `--allow-stop` stops the machine instead. A node without a host agent, and the only node, reboot undrained. The host agent's tests save a machine and restore it, once, against a stand-in Cloud Hypervisor, and boot it instead when its spec changed. `just kvm-e2e` reboots its node with `apply --reboot` while it's the cluster's only one, and finds its machine restored: the same boot ID, a process still counting, and a file it holds open on the workspace still written.

Rebalancing (step 6) is built: `anastroctl cluster host rebalance` (`POST /v1/hosts/rebalance`, `cluster:operator`) asks `schedd` for step 6 and waits until it's done (`--no-wait`, `--timeout`), printing each move. There's one rebalance at a time, so asking while one is under way reports on that one: the moves planned, moving, moved and skipped (each with why); `GET /v1/hosts/rebalance/{id}` reports on any. `schedd` weighs a migration group's ready, uncordoned dedicated workers, or its converged nodes if it has no workers, since placement prefers workers. For the same reason, machines on a converged node beside workers (a drained worker's, say) move to the workers first, each to the one the move evens out most, whenever one takes it. Each pass it plans again from where the machines are, counting moves under way as arrived. It moves a machine off the most loaded host it can, to the host in its group the move evens out most, if the move evens the group out at all (with hosts the same size: if the target with the machine ends below where the source was) and the target takes the machine as any live move's target must: its tolerations, the caps, and a Cloud Hypervisor no older than the source's and at most two versions newer. It asks for the first moves whose hosts, at either end, have fewer than `parallel` live moves under way, as `Machine.Move` does (live, naming the target). Only machines that run, have a workspace and have no bash call under way move, each at most once per rebalance, the biggest first. One whose live moves fail, or whose target no longer has room, keeps running where it is and is reported skipped, and the next machine is tried. A rebalance a rollout asks for (`after_rollout`) moves nothing if `schedd`'s config has `rebalance = false`. The operator key a rollout connects with may ask for one and follow it. Tested in process against Postgres with fake host agents: an unbalanced cluster evens out `parallel` at a time, migration groups, versions and bash calls are kept to, a failed move is skipped, and a balanced cluster moves nothing, and machines on a converged node move to the workers; and a rollout that drained a node rebalances after it, unless `rebalance = false`.

Not yet: port forwards (there are none to keep yet), restoring machines across an upgrade that changes the guest image or Cloud Hypervisor (they boot instead), preferring hosts already on a new release that keeps Cloud Hypervisor's version, and the build-time version check and its VM test.

---

## 10. Observability of the control plane itself

- `anastrod` exports OTLP directly from every role (no collector process): node metrics, service health, Postgres (from its statistics views, which `machined` queries itself: no `postgres_exporter`), Patroni role/lag, etcd health, WAL-G archive lag and last base backup time, cloudflared connection state, iroh connection stats, `secretd` sealed/unsealed.
- DWFS metrics: active leases (RW/RO), CAS conflicts and fenced writers, `portability_lag_seconds` reported by runners (p50/p95), temp credentials minted, key unwraps, GC bytes reclaimed, repack backlog, tombstoned bytes awaiting deletion, location-index size, per-org referenced/exclusive bytes.
- Thread and machine metrics: active threads, running and stopped machines, steering and rollback counts, approval wait time, sidecar restarts, model-call latency and errors per provider.
- Built-in alerts (emitted as events and OTLP): `PostgresNoPrimary`, `ReplicationLagHigh`, `WalArchiveStalled` (> 5 min), `BaseBackupMissed`, `BackupVerifyFailed`, `NodeSealed`, `TunnelDown`, `EtcdQuorumAtRisk`, `CertExpiringSoon`, `PortabilityLagHigh`, `GcStalled`, `KeyProviderUnavailable`, `StoreUnreachable`.
- `anastroctl node status` aggregates all of the above into a single pass/fail view per node.

What's built so far: every node checks itself every 30 seconds and reports what it finds in `GET /v1/health`'s `alerts`, beside `failing`: alerts don't make a node unhealthy, so they don't hold back an upgrade. With the tunnel on, each control-plane node raises `TunnelDown` (its `cloudflared` isn't connected to Cloudflare's edge) or `TunnelStopped` (the watchdog stopped it for a failing hooks listener, §11.5). `anastroctl node status` prints them under each node. Alerts about the whole cluster come from the Postgres primary: `BackupsDisabled`; `BaseBackupMissed` (none in the store, or the one after the newest is an hour past its scheduled time; the store is listed every 10 minutes, and every round while it's missed); `WalArchiveStalled` (the last archive attempt failed and none has worked for 5 minutes); `BackupVerifyFailed` (the latest `backup.verify*` event is a failure); `ReplicationLagHigh` (a replica over 16 MiB behind); `EtcdQuorumAtRisk` (one more member down and etcd loses quorum). Any HA node raises `PostgresNoPrimary` when no member leads. The primary records each alert raised or cleared as an `alert.raised` or `alert.cleared` event (subject `alert:<name>`). A `machined` that starts on the primary takes what's raised from the latest of these events, so a restart neither raises (nor exports) again an alert that's still raised, and clears one that went while it was down. The single-node VM test sees `BackupsDisabled` until backups are on, and `BackupVerifyFailed` until a verification passes again; the HA test sees `EtcdQuorumAtRisk` while a replica is cut off. Every node with the filesystem on and the built-in key provider raises `KeyProviderUnavailable` while `keyd` lacks its keys or its unit isn't active (§13.13), and a control-plane node with the KEK raises `SecretStoreUnavailable` while `secretd`'s unit isn't active (§8.7). Not yet: the alerts that need what isn't built (`TunnelDown`, `CertExpiringSoon`, the other DWFS ones, `StoreUnreachable`). `NodeSealed` is the `secrets` check in `failing`.

OTLP: with `observability.otlp_endpoint` set, `machined` on every node pushes its metrics there after each round of alerts, as OTLP over HTTP with JSON bodies (`POST <endpoint>/v1/metrics`, which collectors and hosted backends take), with the headers in `observability.otlp_headers`, each read from the secret it names (so a new one is sent with `anastroctl cluster unseal` before the config takes). The config is read every round: a change is live, and `anastroctl cluster apply` says where metrics now go. Resource attributes: `service.name = "anastro-machined"`, `service.namespace` (the cluster's name), `service.instance.id` and `host.name` (the node), `service.version` (the image version), `anastro.cluster.id`, `anastro.cluster.name`, `anastro.node.name`. Metrics are gauges unless called sums (cumulative, since Postgres last reset its statistics): `anastro.node.healthy` (1 when `GET /v1/health` finds nothing failing), `anastro.node.failing{check}` (1 per failing check, as `failing` names it), `anastro.node.sealed` (1 while the node lacks a secret its config needs), `anastro.alert.active{alert}` (each built-in alert, 1 while the node raises it and 0 otherwise), `anastro.postgres.primary` (1 on the node that takes the writes). In HA mode: `anastro.postgres.member{role,state}` (the node's Patroni member), `anastro.postgres.replication_lag_bytes` (on a replica, when Patroni knows), and from the primary `anastro.etcd.member_healthy{member}`. From the primary with backups on: `anastro.backup.wal_archive_age_seconds` (since the last segment archived), `anastro.backup.wal_archive_failures` (a cumulative sum: `pg_stat_archiver`'s `failed_count`), `anastro.backup.base_backups` and `anastro.backup.base_backup_age_seconds` (as last listed for `BaseBackupMissed`), `anastro.backup.verify_ok` and `anastro.backup.verify_age_seconds` (the latest verification). Postgres's own, on every node from one query of its statistics views a round (so no `postgres_exporter` daemon, and no Prometheus text to parse), each labeled `role` (`primary`, or `replica` while in recovery): per database (`database`, all but the templates), `anastro.postgres.database_size_bytes` and `anastro.postgres.xid_age` (`age(datfrozenxid)`), and the sums `anastro.postgres.commits`, `anastro.postgres.rollbacks`, `anastro.postgres.blocks_hit` and `anastro.postgres.blocks_read` (the cache hit ratio is hit / (hit + read)), `anastro.postgres.deadlocks`, `anastro.postgres.conflicts` (queries a replica canceled for recovery), `anastro.postgres.temp_files` and `anastro.postgres.temp_bytes`; `anastro.postgres.xid_headroom` (transaction IDs left before the oldest database wraps around: 2^31 less its age; Postgres stops taking writes 3 million short); `anastro.postgres.backends{state}` (client connections, as `pg_stat_activity` has them) and `anastro.postgres.max_connections`; `anastro.postgres.oldest_transaction_seconds` (0 with none open); `anastro.postgres.locks{mode}` (held) and `anastro.postgres.locks_waiting`; the sums `anastro.postgres.checkpoints{kind}` (`timed`, `requested`), `anastro.postgres.checkpoint_milliseconds` (writing and syncing), `anastro.postgres.checkpoint_buffers_written`, `anastro.postgres.bgwriter_buffers_written`, `anastro.postgres.buffers_allocated` and `anastro.postgres.wal_bytes`; and `anastro.postgres.replica_lag_bytes{replica,state}`, each replica streaming from the node and how far it is behind in replaying WAL (`pg_stat_replication`). Each alert a node raises or clears is also a log record (`POST <endpoint>/v1/logs`): event name `anastro.alert.raised` (WARN) or `anastro.alert.cleared` (INFO), attributes `alert.name`, `alert.state`, `alert.detail`; up to 100 wait for an endpoint that's down. A failing export is logged when its error changes, and once when it works again. The single-node VM test runs an OpenTelemetry Collector beside the node, turns export on with a bearer token from the secrets, and finds `BackupsDisabled` active with the token in the request and Postgres's own metrics (the `anastro` database's commits and size, `max_connections` as configured), then the backup metrics, and `BackupVerifyFailed` raised and cleared as records. Not yet: iroh and cloudflared stats, and traces.

---

## 11. Networking

### 11.1 Ports

| Port | Proto | Scope | Service |
|---|---|---|---|
| 7444 | UDP (QUIC) | Any (outbound + hole-punched) | iroh endpoint (`anastro/node/1`, `anastro/api/1`, `anastro/agent/1`, `dwfs/1`, `dwfs-key/1`) |
| 5432 | TCP | Private CIDR only | Postgres |
| 8008 | TCP | Private CIDR only | Patroni REST (health/leader). Switchover, restart and config changes need basic auth; only `machined` has the password |
| 5433 / 8009 | TCP | Private CIDR only | The other major's Postgres and Patroni REST, during a major upgrade (§6.5) |
| 2379 / 2381 | TCP | Private CIDR only | etcd client / peer; peers require mTLS from the cluster CA |
| 2380 | TCP | Private CIDR only | Temporary legacy peer listener during migration from plaintext membership |
| 51820 | UDP | Between CP nodes | WireGuard (only if enabled) |
| 3901 | TCP | Between storage nodes (private CIDR) | Garage RPC (§12.5); its S3 and admin APIs listen on loopback only |
| 3340 | TCP | Private CIDR only | `anastrod relay`, plain HTTP for cloudflared (only if `run_relay = true`; no public port) |
| 7446 | TCP | Loopback only | `apid`'s hooks listener, for this node's cloudflared (only with `[cloudflare] enabled`, §11.5) |
| — | outbound | — | cloudflared → Cloudflare edge; WAL-G → backups bucket; `schedd` → workspaces bucket (GC, repack); `apid` → Cloudflare API (temp credentials) |

A host firewall (nftables, generated from config) drops everything else.

Etcd peer identities are generated by `anastroctl cluster bundle init`: an operator-held, ten-year cluster CA and one-year certificates with each node's private IP as SAN and client/server usage. `cluster unseal` delivers public trust and leaf identities through the sealed-secret path. Control-plane nodes hold sealed recovery copies of the peer identities so a replacement pinned in signed config receives its own identity from a surviving peer. The CA private key stays in the operator bundle. `cluster bundle renew-etcd` renews leaf certificates; unseal nodes afterwards. For CA rollover, run `cluster bundle etcd-ca prepare`, unseal **every** node, then `activate`, unseal every node, then `finish` and unseal every node. Preparation distributes overlapping trust before new identities; finishing removes old trust. Certificate updates restart etcd one node at a time, refusing to rotate without a healthy quorum outside that node. Keep the encrypted bundle backed up and renew before expiry. If all peer identities have expired and quorum is already lost, renew them offline, then explicitly run `cluster unseal --recover-etcd` for every peer. This recovery path bypasses quorum and restart-lock checks, starts restarts without waiting for quorum, and preserves member data and membership. Ordinary unseal never bypasses those safeguards. The restart reservation has a 120-second acquisition lease, then atomically becomes non-expiring before the systemd job starts. Expired acquisition cannot start a job, and a long restart cannot lose exclusivity. Successful completion releases it only after the local etcd health check passes. A failed job, cancelled task or crashed `machined` retains the reservation. After explicit recovery, verify all members are healthy and no etcd restart jobs remain on any node, then clear `/anastro/operations/etcd-restart` with `etcdctl --endpoints=http://<healthy-peer-private-ip>:2379 del /anastro/operations/etcd-restart` from an operator computer on the private network before resuming ordinary rotations.

Fresh clusters open only the TLS peer listener. Existing HTTP members temporarily listen on both ports. Each member switches its advertised peer URL only after every configured peer answers an authenticated TLS probe. Once all membership URLs use TLS and quorum survives the restart, the node persists the TLS-only state and closes its legacy listener. Client URLs remain private HTTP for Patroni and local recovery; client access has the private-network trust boundary, distinct from authenticated peer transport.

### 11.2 CP nodes in different sites

If CP nodes don't share a private network, set `[network.wireguard] enabled = true`. `machined` generates WireGuard keys on `STATE`, exchanges public keys over iroh during join, and builds a full mesh; `network.private.cidr` is then assigned on the `wg0` interface. Postgres/etcd see ordinary IPs. Synchronous replication across sites adds WAN latency to every commit — keep CP nodes within low-latency reach of each other.

### 11.3 Relays

iroh relays carry traffic when two endpoints can't reach each other directly. They see only QUIC-encrypted datagrams.

- **One relay per control-plane node, each on its own hostname** (`relay-1.anastro.example.com`, …), on the cluster's single tunnel. Each hostname is routed to *its* node's private address (`http://10.10.0.11:3340`), so any cloudflared replica can carry it. The routes are derived from `node.iroh.relay_url` (§11.5). A relay can't sit behind one load-balanced hostname: each relay process only knows the endpoints connected to it, and relays don't share state. A load balancer would land the sender and the receiver on different relays. Redundancy comes from having several relays, not from balancing one URL.
- **Each node's home relay is pinned** to its own relay (`node.iroh.relay_url`). That makes the node's address static (§5.5), so no address lookup is needed for the control plane. It also gives the relay the same fate as its node: if `relay-1` is down, so is the only thing behind it.
- **Everything else dials the control plane.** Devices and host agents connect out to CP nodes, and CP nodes reach agents over the agent's existing stream (`anastro/agent/1`), so the CP never needs their addresses. Runners that need each other's addresses (pack sharing, §13.8) ask the control plane over the iroh connection they already hold. That needs no new authentication and no public lookup.
- **Fallback.** If the tunnel path doesn't hold up, one or two small public hosts run the same image with `roles = ["relay"]`, listed in `iroh.relays`. CP nodes pin to one of them through `node.iroh.relay_url`.
- Whether the tunnel carries relay traffic well (WebSocket upgrades, and the loss of QUIC address discovery, which needs UDP) has to be proven before v1; it is the first networking milestone. Without address discovery, nodes behind NAT learn fewer direct candidates, so more traffic may stay relayed.

Public default relays and n0 discovery are never used.

### 11.4 Enrolled endpoints

Every node keeps a list of the endpoint IDs allowed to reach it: control-plane nodes, approved devices (§18.3), and enrolled host agents and runners.

- **Postgres is the source of truth** (`auth.nodes`, `auth.devices`). A control-plane node registers its own key (which `machined` creates) when `apid` starts; devices are added by approval (§18.3). Every node's `apid` re-reads the set every 2 seconds and writes it atomically to two files: the endpoint IDs for the local relay, and each endpoint's identity and cluster role for `machined`. Neither reads the database. `machined` keeps using the last snapshot while Postgres or `apid` is down, so enrolled operators can still reach the node API; a revocation can't land then either, since it is a database write. Whoever can write the `auth` schema can enroll an endpoint; that is no more than they could already do, since `apid` and the database are the cluster's trust root.
- **Operator keys** from the node's running config are admitted too, by `machined` and by the node's relay, without the database (§4.4). So is the operator bundle's recovery key (`/run/anastro/recovery-key`, rendered from `auth/recovery_public_key`), which the API gate lets do nothing but recover an admin (§18.3).
- **Live invites and recovery links** are in the set too, by their key (`auth.enrollments.endpoint_id`), until used or expired: the gate lets them only say what they're for and redeem themselves (§18.3).
- **Relays** admit only enrolled endpoints. iroh's relay handshake proves key possession before the access check, so strangers can't use the cluster's relays for bandwidth or reach a node through them.
- **iroh endpoints** reject unenrolled peers in the `after_handshake` hook, before any request is read. This is defense in depth below authorization (§18.5), not a replacement for it.
- **Revocation takes effect within seconds on every node.** Relays disconnect a revoked endpoint, and `machined` closes its open connections, as soon as the set changes.
- **Host agents** are enrolled by registering (§5.2): once `apid` has checked the node's proof, the host's endpoint is in the set every node's `apid` publishes, as a `host` identity, which holds no role on the node or cluster API. Before it has registered, a host agent gets through the relays with its node's word: it presents `<node endpoint>.<node proof>` as the relay's auth token (`agent_proto::relay_token`, the proof it registers with), and a relay admits an endpoint whose token is a valid proof for it by a node whose endpoint the relay's node signed config names. `machined` keeps those endpoints in `/run/anastro/relay-nodes` for the relay, from the config alone, like the operator keys; a control-plane node's config names every node in the operator's context, workers included (§2.3). So a worker anywhere reaches the control plane through a relay, registers, and is enrolled from then on. Removing a drained host revokes its enrollment and publishes its endpoint plus the node key whose host-agent proofs must be refused. The node key retains its separate control-plane enrollment. Every relay checks this denial before enrollment or proof admission and revalidates live sockets every second, including proof-only sockets and nodes removed from signed config. Explicit admin admission clears the removal tombstone and restores bootstrap. The dedicated denial snapshot is refreshed every two seconds from the primary database and expires after 30 seconds. Missing, unreadable, malformed or expired denial state refuses database enrollment and proof admission and disconnects those live relay sockets. Only operator and node keys named in signed configuration remain reachable for sealed-node recovery; fresh explicit endpoint denial takes precedence even over those keys. A node isolated from the primary therefore cannot indefinitely trust pre-removal host enrollment. Direct iroh node access still uses its last enrollment snapshot.
- **Metadata.** Cloudflare and the relays can see which endpoints talk, when, and how much. Payloads are end-to-end encrypted between the two endpoints.

### 11.5 Cloudflare Tunnel

The tunnel is optional, and it never carries the API or the UI: those are reached over iroh only (§18.2). It carries three kinds of public traffic, and gives the cluster no public IP or inbound port for them:

- **Relays**, one hostname per control-plane node (§11.3), routed to that node's relay on the private network. iroh relays are stateful, so they can't share a load-balanced hostname, and iroh's relay client replaces a relay URL's path, so they can't share one by path either. Cloudflare sees only QUIC ciphertext, and who talks to whom.
- **The hooks hostname** (`cloudflare.hooks_hostname`), load-balanced across every node's connector: GitHub's webhooks (signed, deduplicated and re-read from GitHub, §19.1) and its installation setup redirect, the redirect store, `/.well-known/anastro`, and `/healthz`.
- Nothing else: everything else is a 404 at the connector.

```toml
[cloudflare]
enabled        = true
tunnel_id      = "6ff42ae2-765d-4adf-8112-31c55c1551ef"    # cloudflared tunnel create <name>
credentials    = "secret:cloudflare/tunnel_credentials"    # its ~/.cloudflared/<tunnel_id>.json
hooks_hostname = "hooks.example.com"
healthz_watchdog = true
```

**A locally managed tunnel.** The tunnel's ingress is what `machined` renders on each control-plane node (`/run/anastro/cloudflared.yml`), not the Cloudflare dashboard's, so whoever administers the Cloudflare account can't point a hostname at another service on the private network: the hooks hostname to `apid`'s hooks listener (`127.0.0.1:7446`), each `node.iroh.relay_url`'s hostname to that node's `<private address>:3340`, then `http_status:404`. DNS records (`cloudflared tunnel route dns <tunnel> <hostname>`) are the operator's, one per relay plus the hooks hostname. With `enabled`, validation requires the tunnel ID, its credentials and the hooks hostname, and an `https://` relay URL of its own on every control-plane node.

**`cloudflared`** (`anastro-cloudflared.service`) runs on every control-plane node, as its own user, with the credentials JSON as a systemd credential. The node's firewall table (§11.1) lets that user reach only Cloudflare's edge (7844, and 443 for its API), DNS, the hooks listener on loopback, and the control-plane relays on 3340: nothing else on loopback or any private network. With `healthz_watchdog`, `machined` stops the connector while the hooks listener fails `/healthz`, so the tunnel's other connectors take its traffic, and starts it again once it answers.

**The hooks listener** is a separate listener in `apid`, on loopback, mounting only the routes above; no API operation is reachable on it, whatever the path. Bodies are capped at 5 MiB, and requests are limited per source, by the `CF-Connecting-IP` Cloudflare's edge sets (300 a minute).

**The redirect store.** With a hooks hostname, providers' redirects (GitHub account links as `github`, connectors' OAuth as `connector`) come back to `https://<hooks>/v1/redirects/<flow>` instead of a loopback port or a custom scheme, so every client finishes a flow the same way, and none needs to be listening when the browser comes back:

1. The client starts the flow over iroh and names its kind (`cli`, `desktop`, `ios`). `apid` records the kind and the user with the flow's state (`integrations.redirects`, under the state's SHA-256), and returns a claim secret.
2. The landing page keeps the redirect's parameters (everything but the state: code, error, and a connector's `iss`, `mcp_server` and `mcp_issuer`; at most 16) for 15 minutes and never redeems anything, and makes a one-time landing code (eight characters of Crockford's base32, `XXXX-XXXX`, kept hashed; migration 0100). For the apps it redirects to `anastro://redirects/done?flow=<flow>&state=<state>&verifier=<code>`, which carries no provider code and no secret, and which the app takes to the flow's page (Settings for `github`, Settings → Connectors for `connector`); for `anastroctl` it shows the code to type into the terminal, and says never to give it to anyone. The kind comes from the flow, never the URL. The first redirect for a state wins.
3. The client claims the parameters over iroh (`POST /v1/redirects/claim`, `{state, claim, verifier}`), as the user who started it, once; until the browser comes back the claim is a `202`, and without the landing code a `428`, on which `anastroctl` asks for it. A wrong code is a `403` and spends the redirect, so it can't be guessed. The code binds the claim to the browser that came back: someone who starts a flow and sends its link to another person (GitHub doesn't ask again once you've authorized the app) gets their redirect, but the code goes only to that person's app or page, so the flow gets them nothing. Then it finishes as it would have (`POST /v1/integrations/github/user`), and shows which GitHub login it linked. A connector's Connect (`POST /v1/mcp-servers/{id}/connect` with `client`) answers with `state` and `claim` too, and its redirect URI is `https://<hooks>/v1/redirects/connector?mcp_server=…&mcp_issuer=…`, registered with the authorization server as before (dynamic registration, or the exact URI for a manual client); `POST /v1/mcp/oauth/claim` (`{state, claim, verifier}`) takes the redirect and finishes the token exchange in one step, with the same server and issuer binding as the UI proxy's callback (§19.9), and answers the server's name. `anastroctl connector connect` uses it, and so do the apps; a browser through `anastroctl ui` keeps the proxy's callback.

**Where the apps open a flow.** The macOS and iPhone apps open an account link or a connector's authorization in an `ASWebAuthenticationSession` with callback scheme `anastro` (the UI asks through the app's `open_auth` command), so only the app that started it receives the `anastro://` link back, and it shares the system browser's sign-ins. On Windows and Linux the flow opens in the system browser and comes back by the deep link.

A code Cloudflare sees is useless without the app's client secret, which only `apid` has, and an app that hijacks the `anastro://` scheme (possible on Windows and Linux) gets only the state, which nothing redeems without the claim secret and the client's device key. It works with any self-hosted hostname, with no per-build setting in the apps. The GitHub App manifest flow stays on loopback or the deep link: its code yields the app's private key with no secret, so it never crosses the tunnel. Without a tunnel, clients keep today's loopback and `anastro://github/callback` callbacks.

**`/.well-known/anastro`.** `anastroctl cluster apply` signs, with the config, a document naming the cluster, its control-plane nodes (endpoint IDs as the operator's client file has them, and relay URLs), the hooks hostname and `cluster.operator_keys`: Ed25519 over `anastro-wellknown/1\n<issued_at>\n<document>`, by an operator key (never a deploy key). Each control-plane node checks it against the config's own operator keys and cluster ID, refuses one older than the one it serves, keeps it with the config, and serves it; a config a deploy key signed (§4.4) keeps the document the node already has. TLS for the hooks hostname ends at Cloudflare, so clients trust it only by its signature:

- The client file pins the cluster's `operator_keys` and `hooks` hostname (sign-in links carry them), and keeps the last document's `wellknown_issued_at`, refusing an older one.
- When no node answers, `anastroctl` fetches the document, verifies it with a pinned key, and updates the context's nodes and relays (keeping direct addresses, and the workers the context lists, which the document doesn't name), then says to run the command again. A document lists the current operator keys, so a client follows a rotation the way nodes do.
- `anastroctl login <hooks hostname> --operator-key <key>` adds a cluster by name: the key (or its first 16 hex digits) must be the document's signer; without it, the signer is shown and must be confirmed on a terminal.

What's built so far: all of the above, tested with rendered ingress and firewall rules, the hooks listener and redirect store on real Postgres, and the document's signing and verification; not yet against Cloudflare itself. `cloudflared` serves its metrics and `/ready` on `127.0.0.1:7447`. Each control-plane node's 30-second self-checks raise `TunnelDown` when the tunnel is on and `/ready` doesn't answer (the connector has no connection to Cloudflare's edge), and `TunnelStopped` instead when the watchdog stopped it because the hooks listener fails `/healthz`, since the tunnel's other connectors carry its traffic meanwhile. Connectors' OAuth through the redirect store and the apps' authentication session are tested with a fake authorization server on real Postgres, a web test of the app's return, and the macOS and iOS builds; the session itself hasn't been tried on a device yet.

---

## 12. Object storage

### 12.1 Named stores

Object storage is configured once as named stores under `[storage.<name>]`. Features point at a store by name: `backup.store` and `filesystem.store`. There are two stores, `backups` and `workspaces`.

| Provider | Fields | Use |
|---|---|---|
| `r2` | `account_id`, `bucket`, `prefix`, credentials, `temp_credentials` | Default. No egress fees, which matters because runners roam and re-read packs. |
| `s3` | `endpoint`, `region`, `bucket`, `prefix`, `path_style`, credentials, optional `sts_role_arn` | Any S3-compatible store (AWS, Garage, SeaweedFS). |
| `garage` | `replication` | Workspaces only: Garage on the cluster's own `storage` nodes, behind Anastro's gateway (§12.5). |
| `local` | `path` | A directory under `/var/lib/anastro-objects/` on `EPHEMERAL`. **Single-node clusters only**: not durable, and only runners on the same node can use it. |

**Backups and workspaces must use different buckets.** Validation rejects two stores that resolve to the same bucket with overlapping prefixes. The two stores differ on every axis that matters:

| | `backups` | `workspaces` |
|---|---|---|
| Contents | WAL-G base backups and WAL, rendered configs | DWFS packfiles, ref manifests, snapshot objects |
| Writers | `wal-g` on the Postgres primary | Runners (`dwfsd`) with lease-scoped credentials; `schedd` for repacking |
| Who deletes | WAL-G retention only | DWFS GC and repacking only |
| Credentials | Bucket-scoped token, control plane only | Root token on the control plane; runners get temporary credentials |
| Needed to bring the cluster back? | Yes (bootstrap-class) | No; needed to read workspaces afterwards |
| Encryption | WAL-G client-side (`backup.encryption_key`) | DWFS client-side (OCK/LMK, §13.13) |
| Size profile | Grows with Postgres | Grows with every workspace in every org |

Separate buckets mean a GC bug can never delete a backup, a leaked runner credential can never reach backups, and each bucket can have its own lifecycle and lock rules.

### 12.2 Object layout

```
backups bucket
└── pg/<cluster_id>/
    ├── wal-g/basebackups_005/…
    ├── wal-g/wal_005/…
    └── configs/<backup_name>/<node>.toml        # rendered, secret refs only

workspaces bucket                                 # DWFS objects (§13.3, §13.8)
└── o/<org_id>/
    ├── packs/<pack_id>                           # pack_id = BLAKE3(pack bytes), immutable
    ├── snap/<snapshot_id>                        # ref manifest + snapshot object
    └── pd/<blob_digest>                          # large Pi Durable payloads (§6.6), encrypted
```

The control plane writes nothing else into the workspaces bucket. DWFS GC only touches `packs/` and `snap/`; `pd/` blobs have their own two-phase GC. Every org has its own prefix.

### 12.3 Credentials

```mermaid
flowchart LR
    SEC[secretd] -->|backups root creds| WALG[wal-g]
    SEC -->|workspaces root creds| SCH[schedd<br/>GC · repack]
    SEC -->|Cloudflare API token| API[apid]
    API -->|"temp creds: bucket=workspaces, prefix=o/ORG/,<br/>read-only, TTL ≤ lease"| RUN[dwfsd runner]
    API -->|"presigned PUT URL per pack"| RUN
    RUN -->|"get / range-get (temp creds)"| R2W[(workspaces bucket)]
    RUN -->|"put (presigned URL)"| R2W
```

- **Root credentials** never leave the control plane. `wal-g` gets the backups store's; `schedd` gets the workspaces store's (GC, repacking, reindexing).
- **Runners read with lease-scoped temporary credentials**, as the key model requires (§13.13): read-only, scoped to the workspaces bucket and the prefix `o/<org>/`, valid no later than the lease and its source grant (and capped by `temp_credentials.max_ttl`), minted at `AcquireLease` and refreshed at `RenewLease`. For `r2` this uses R2's temporary access credential API with the configured Cloudflare API token; for `s3`, STS `AssumeRole` with a session policy whose `aws:CurrentTime` condition enforces the shorter lease lifetime even though STS sessions have a 15-minute minimum.
- **Runners write through presigned PUT URLs.** R2's writable temporary credentials also allow deletes, so writers never get them. Instead, an RW lease holder asks `apid` for a presigned PUT URL per pack (`PresignPuts([pack_id])`), valid for that one object key for a few minutes. Because pack IDs are content hashes, the URL can only ever store that exact pack. **Runners can never delete or overwrite anything**; only GC removes data.

### 12.4 Setup and operations

Recommended R2 setup: two buckets in the same account, and three tokens:

| Token | Permission | Secret path |
|---|---|---|
| Backups | Object read/write on the backups bucket | `storage/backups/{access_key_id,secret_access_key}` |
| Workspaces | Object read/write/delete on the workspaces bucket | `storage/workspaces/{access_key_id,secret_access_key}` |
| Temp-credential minting | Cloudflare API token allowed to create R2 temporary credentials for the workspaces bucket | `storage/workspaces/cf_api_token` |

Optionally, add an R2 bucket lock rule on the backups bucket, shorter than `retain_full` × base-backup interval, so a compromised control plane can't delete recent backups.

```
anastroctl cluster storage test backups        # put, get, range-get, list, delete on a probe object; clock skew check
anastroctl cluster storage test workspaces     # same, plus mint read-only temp creds and a presigned PUT, and prove neither can delete or escape its prefix
anastroctl cluster storage usage workspaces    # per org: referenced, exclusive, tombstoned bytes
anastroctl cluster storage migrate workspaces --to workspaces-r2
                                    # copy all objects to another store (content-addressed: a straight copy,
                                    # verified by BLAKE3), switch filesystem.store, keep the old one read-only
```

`migrate` is how a single-node test cluster on `provider = "local"` moves to R2 without touching any snapshot IDs.

What's built so far: named stores in the config, with fields per provider (`r2`: `account_id`; `s3`: `endpoint`, default AWS's for `region`, `path_style`, default true, and `sts_role_arn`; `local`: `path`; and `bucket`, `prefix`, credentials and `temp_credentials = { api_token, max_ttl }`). Validation refuses a field the provider doesn't use, a prefix that doesn't end with `/`, two stores whose bucket and prefix (or directory) overlap, a workspaces store that can't mint runners' credentials (R2 without `temp_credentials.api_token`, S3 without `sts_role_arn`), and a `read_only` store that a feature uses. Backups were already on `backup.store`; WAL-G now follows `path_style` and the store's endpoint. The `objstore` crate opens a store as an `object_store` client with its root credentials from the node's secrets, and implements §12.3 for `apid` and runners: `Minter::mint(org, until)` returns read-only credentials for `<prefix>o/<org>/`, valid until `until` capped by `max_ttl` (R2: `POST /accounts/<id>/r2/temp-access-credentials`, `object-read-only`, the org's prefix, parent key the store's own; S3: STS `AssumeRole` with a session policy allowing `GetObject` and `ListBucket` under the prefix; `local`: the directory, read-only by convention, since runners on the node read it directly); `Minter::presign_put(org, pack_id, ttl)` returns a SigV4 presigned PUT for that pack's key that also signs `If-None-Match: *`, so the URL can't overwrite (412 means stored; a `local` store's is a `file://` URL written only if nothing is there); `reader(creds)` is a runner's read-only, org-rooted client. STS won't issue credentials for less than 15 minutes, so an S3 store's outlive a short lease by up to that. `anastroctl cluster storage test <store> [-n node]` (`POST /v1/storage/{store}/test`, `cluster:operator`) runs the checks on a node, with its credentials: probe put, get, range-get, list and delete, and the store's `Date` within 5 minutes of the node's; for `filesystem.store`, also a pack through a presigned PUT, a second PUT that must not replace it, a read with minted credentials, and proof that those credentials can't delete it or read outside the org's prefix. `anastroctl cluster storage migrate <store> --to <other> [-n node]` (`POST /v1/storage/{store}/migrate`, `cluster:admin`) copies every object on the node (for a `local` store, the node that holds it), each read back and compared by BLAKE3, a pack also against its ID, leaving objects the target already holds with the same contents; it then sets `backup.store`, `filesystem.store` and `pidurable.payload_store` that named the old store to the new one in `anastro.toml`, and the old one `read_only = true` (layout and comments kept). The operator applies, and runs it again to copy what was written before the nodes took the new config. Tested against fakes of Cloudflare's API and STS, AWS's SigV4 examples, and `local` stores, and with `just s3-test` against a real S3-compatible store (RustFS in Docker, with its STS): every `storage test` check, and runners' uploads through `dwfs/1` (§13.10); and `just kvm-e2e` runs the machines' lane on an S3 workspaces store (RustFS on its node, §16.3), where `dwfsd` reads with STS credentials and uploads through presigned PUTs, and `schedd`'s GC lists and deletes with the root credentials. `Minter::presign_object` presigns any DWFS object key (`o/<org>/packs/<id>` or `o/<org>/snap/<id>`), with `presign_put` the pack case. Not yet: `storage usage` (it needs the DWFS catalog, §13.12), a test against R2 itself, and `StoreUnreachable`.

### 12.5 In-cluster workspaces store (`provider = "garage"`)

A cluster can keep its workspaces store on its own disks instead of R2: nodes with the `storage` role run [Garage](https://garagehq.deuxfleurs.fr/), and an Anastro gateway in front of it gives runners exactly the credentials of §12.3. Backups stay on an external store: the cluster can't be its own backup (§9.5).

```toml
# anastro.toml
[storage.workspaces]
provider    = "garage"
replication = 3            # copies of every object, each on another storage node; default 3, at most the storage nodes there are

[filesystem]
store = "workspaces"

# nodes/store1.toml
[node]
roles = ["storage"]        # or alongside "controlplane" / "worker"

[node.storage]
objects_disk = "/dev/disk/by-id/nvme-…"   # formatted if empty, mounted at /var/lib/anastro-objects-garage
zone         = "rack-a"                   # the failure domain: default the node's name
capacity     = "80%"                      # of objects_disk offered to Garage (default 90%)
```

A `garage` store takes no `endpoint`, `bucket`, `prefix` or credentials: Anastro creates the one bucket (`anastro-<store>`) and every key itself. Only the workspaces store may be `garage`; validation refuses it for `backup.store`, refuses `replication` above the number of storage nodes, and refuses a `garage` store with no storage node.

**Why a gateway.** Garage speaks S3 but lacks three things the workspaces store needs:

| Need (§12.3) | Garage | The gateway |
|---|---|---|
| Read-only credentials scoped to `o/<org>/`, expiring with the lease | Keys can expire and be read-only, but are granted whole buckets, never prefixes | Mints its own credentials and allows only `GET`, `HEAD` and listing under the org's prefix |
| A presigned PUT that can't overwrite (`If-None-Match: *`) | Ignores the header on `PutObject` | Refuses a PUT whose key exists, and checks a pack's body against its BLAKE3 ID |
| Reachable from every runner, encrypted in transit | Plain HTTP on the node's network | Served over iroh, so a worker behind a relay (§11.4) reaches it like any other cluster service |

A bucket per org with real Garage keys would avoid writing a gateway, but would change the object layout, GC and validation for every provider, and still leave the other two rows.

**What runs on a storage node.** `machined` adds two services:

- `garage`, pinned like Postgres: metadata on `objects_disk` beside the data, its S3 API (3900) on loopback only, and RPC (3901) and its admin API (3903) on the node's address, which only the private CIDR reaches (§11.1), for the other storage nodes (on loopback when it's the only one). Its `rpc_secret` and admin token are in the bundle, on storage nodes only.
- `anastro-objects` (`anastrod objects`), the gateway, with its own iroh key and a node proof like the host agent's (§2.3), serving `anastro/objects/1`: S3 over HTTP/1.1 on each stream, from cluster members only (control-plane nodes and registered host agents). It verifies each request's SigV4 itself, enforces the scope below, re-signs it with Garage's own key, and forwards it to the local Garage. Garage's key never leaves storage nodes.

Each storage node's gateway keeps its own part of Garage's layout: it asks the other storage nodes' admin APIs for their Garage node IDs and connects to them, stages its node's role (its `zone`, and its `capacity` of the filesystem Garage's data is on) when the layout doesn't have it, and applies what's staged, which fails harmlessly until there are nodes enough for `replication` and another node applies it. Once the layout is applied it creates the bucket, imports Garage's key and allows it on the bucket. No one node has to be up for another to join. Removing a storage node drains it first, as with a worker (§9.6): its zone loses its role in the layout, and the node goes once Garage reports its data moved.

**Canonical S3 requests.** The gateway admits one byte representation before it reads a credential. The method is uppercase. The request target is origin-form, with no authority, userinfo or fragment. Path segments are nonempty NFC UTF-8, use uppercase percent escapes only for bytes outside SigV4's unreserved set, and contain no dot segment, encoded slash or backslash. Query pairs have unique names, canonical percent encoding and SigV4 sort order. Every pair uses an explicit `=` except AWS's known valueless S3 subresources: the client sends `?delete`, for example, and the gateway verifies and forwards its single SigV4 spelling, `delete=`. A presigned signature is the final pair, as in AWS's published form. A literal `+` is not a space. Header names and `SignedHeaders` are lowercase, `SignedHeaders` is sorted and unique, header names do not repeat, and values contain no folding, controls, surrounding whitespace or repeated spaces. `Host` is one lowercase authority and an absolute-form target is refused even when its authority matches it. The bytes that pass these checks are the bytes used in the canonical request and Garage request. The gateway drops behavior headers the client did not sign.

This strict form closes several previously accepted collisions. Query parsing decoded `%2B` and `+` to the same signed spelling after different HTTP interpretations, accepted lowercase escapes and duplicate names, and replaced distinct invalid UTF-8 sequences with the same character. Policy decoded an encoded path separator before checking the bucket or org key, while Garage received the original path. Duplicate headers could select one value for the credential or payload hash and pass more than one upstream. These legacy spellings now fail with `AuthorizationHeaderMalformed`; URLs and requests produced by Anastro's SigV4 code and its `object_store` client keep working.

For a reader's ListObjectsV2 request, `prefix` and `start-after` must remain under `o/<org>/`; list numbers, delimiter and token fields have one canonical spelling. Continuation tokens stay opaque. On every page the gateway parses Garage's UTF-8 XML before returning it, checks each `Key` and `Prefix` against the credential's org prefix, and requires consistent truncation and continuation-token fields. A malformed or out-of-scope page becomes a gateway error instead of reaching the reader.

**Credentials.** The store has a **gateway key**, an internal secret on control-plane and storage nodes, from which every credential the gateway accepts is derived, so it keeps no state of its own:

- **Root**: `access_key_id = root.<store>`, the secret derived from the gateway key. `schedd` (GC, repacking) and `apid` (storage test, migrate) use it as they use any store's root credentials: every operation on the bucket.
- **Runners' reads**: `Minter::mint(org, until)` returns an access key that encodes the org and expiry (`r.<org>.<unix until>.<nonce>`), its secret an HMAC of that key under the gateway key, and no session token. The gateway recomputes the secret, refuses one past its expiry, and allows only `GetObject` (ranges too), `HeadObject` and `ListObjectsV2` with a prefix under `o/<org>/`.
- **Runners' writes**: `Minter::presign_put` and `presign_object` presign with the root credentials as for any store; the gateway allows a presigned `PutObject` only once per key, and for `o/<org>/packs/<id>` only if the body's BLAKE3 is `<id>`. Garage has no conditional `PutObject`, so Postgres serializes all gateways: a unique `(store, key)` row commits the first body digest before Garage receives the write, and a row lock covers the integrity check and upload. The gateway returns success for an identical retry and 412 for different bytes. A retry after a crash hashes any object Garage accepted and completes the pending row; if Garage has no object, the same bytes resume the upload. The body is buffered until checked, so a pack that fails its ID check never reaches Garage.

Eight Garage values form one monotonic generation: the current and previous gateway keys, the previous key's deadline, Garage access key ID and secret, RPC secret, admin token and `garage_credential_generation`. `anastroctl cluster bundle rotate-garage` replaces the current credentials, moves the former gateway key into the bounded previous slot, and advances the generation. A node accepts a higher generation only with the complete role-specific set, stores the generation last as the commit record, and refuses a lower generation or different values at the same generation. An interrupted multi-file write leaves a durable pending marker; after restart the node restores none of the Garage group and remains sealed until the complete generation is resent. Garage records the generation in the managed S3 key's name, and the Garage data directory records a root-owned `credential-generation` floor. These records prevent a stale sealed secret, rendered systemd drop-in or restored process environment from importing an old key or starting Garage with old bearer material.

Rotation imports and grants the new S3 key before retiring its predecessor. Garage itself expires that identity five minutes from the import, whether or not reconciliation later fails; deletion is idempotent cleanup. Gateways accept credentials derived from the previous gateway key only until the bundle's matching five-minute deadline. Because Garage has a single RPC secret rather than a dual-secret transition, replicated writes can pause until a quorum has restarted. Operators deploy generation-aware binaries first, run `bundle init` and `unseal` to introduce generation zero, then rotate, unseal storage gateways before clients, and complete the rollout in one maintenance window. To demote a node, stage the new generation on the remaining storage nodes; the removed node refuses its demotion until Garage reports its old S3 identity expired within the bound (or already absent). It then stops `anastro-objects` before Garage and scrubs obsolete runtime, plaintext and sealed files. The current `secrets.age`, not an older backup, is required for disaster recovery after a generation advances.

**Reaching it.** Every node that reads or writes the store (control-plane nodes for `apid` and `schedd`, workers for `dwfsd`) has `machined` forward `127.0.0.1:7448`: each connection goes to a storage node's gateway over `anastro/objects/1` on its node's endpoint, the first that answers (in name order), or on a storage node to its own gateway. A node's rendered config lists the storage nodes with their addresses, relays and zones (`storage_nodes`, filled in like `network.private.members`), and its signed config their endpoints; a storage node's signed config names every node, which its gateway admits. Clients see an S3 endpoint at `http://127.0.0.1:7448` with path-style addressing, and sign requests for that host; the forwarder passes bytes unchanged, so the gateway checks the same signature. Presigned URLs `apid` mints point there too, and work on any node with a forwarder.

**Durability.** Garage keeps `replication` copies, each on another storage node, spread over as many zones as there are (its zone redundancy `maximum`), and answers once a quorum of them has written. Zones should be physical failure domains: on two machines with three storage nodes, `zone` is the machine and `replication = 3` puts a copy on every node, both machines holding one, so any one node can be down without stopping writes. There's no copy outside the cluster; to keep one, use R2. Moving between the two is `anastroctl cluster storage migrate` (§12.4), in either direction.

**Operations.** `anastroctl cluster storage test workspaces` runs §12.4's checks against the gateway, plus a PUT with a body that doesn't match its pack ID, which must be refused. `anastroctl cluster storage status workspaces` shows Garage's layout: each storage node's zone, capacity, use and health, and any rebalance under way.

What's built so far: the config (`provider = "garage"` with `replication`; the `storage` role with `node.storage.objects_disk`, `zone` and `capacity`; the rules above, the storage nodes counted across node files by `validate_nodes`; the rendered `storage_nodes`), the secrets (`anastroctl cluster bundle init` makes the gateway key, Garage access key ID and secret, RPC secret, admin token and generation; rotation adds the bounded previous gateway key and deadline; control-plane nodes get the gateway set, while storage nodes get the complete Garage set), the credentials (`objstore::garage`: the root and reader keys derived from the gateway key, what each may do), SigV4 verification (`objstore::sigv4::verify`, header and presigned), `Minter` for a `garage` store, the gateway (`anastrod objects`, `crates/objects`), which also keeps its node's part of Garage in step as above, and `anastrod objects-prepare`, which mounts `objects_disk` (formatted if it has no filesystem) at `/var/lib/anastro-garage` before Garage starts. `machined` runs `anastro-garage` (Garage 2.5 from nixpkgs) and `anastro-objects` on a storage node with a `garage` store, a storage-only node too, opens 3901 and 3903 to the private CIDR, serves `anastro/objects/1` to the gateway's socket, keeps the gateway's list of the nodes it admits, and forwards `127.0.0.1:7448` on every node that uses the store. Tested: the planner's output; the gateway against a stand-in Garage that checks the gateway's signature; with `just garage-test`, a fresh Garage 2.1 in Docker that the gateway lays out, makes the bucket and key in, and through which every `storage test` check passes (§12.4). `e2e.sh --garage-store` runs the KVM lane on a `garage` store on node1, which node2's `dwfsd` reaches through the forwarder. A storage node without the control plane must be unsealed by the operator (`cluster unseal -n`): peers unseal only control-plane nodes (§8.4). Not yet: a run of that lane, the KVM dev cluster on a `garage` store (several storage nodes), `storage status`, draining a storage node, and changing `replication` once Garage holds data.

---

## 13. Workspace filesystem (DWFS)

DWFS, the durable workspace filesystem, is how every Anastro machine gets its files. Locally it behaves like a fast disk. Behind the scenes, every checkpoint becomes an immutable, encrypted, content-addressed snapshot that any authorized runner can mount, so a machine can be resumed, moved, rolled back or forked with its files exactly as they were.

### 13.1 Goals and non-goals

**Goals**

- **Native-speed local use.** Reads and writes are served from local disk. The network is never on the write path.
- **Exact resumability.** Every Pi Durable checkpoint references a whole-workspace, atomic snapshot (§14.5). Resuming anywhere restores the disk that matches the thread's log.
- **Near-instant moves.** A new runner mounts a snapshot from metadata alone and fetches file data lazily.
- **Cross-platform.** The same snapshot mounts on macOS (NFSv3 loopback) and Linux (FUSE, exported into microVMs over virtiofs).
- **Real-workload compatibility.** git, pnpm, node, python, Xcode, SQLite and database servers work on the mount.
- **Zero plaintext in storage.** Data and metadata are encrypted client-side, and keys are released only to lease holders.

**Non-goals (v1)**

- Multi-writer access across runners. There is exactly one writer per branch, enforced by leases.
- Merging divergent branches.
- Cross-platform portability of regenerable dirs (`node_modules`, `.venv`, `target/`). They are excluded and rebuilt on resume; the format reserves per-platform layers for later (§13.16).
- Live process or memory migration. Pi Durable owns logical state, and services restart on resume.
- Per-workspace crypto-shredding. Shredding is org-level only (§13.13).

**Terminology**

| Term | Meaning |
| --- | --- |
| **Org** | Billing and security boundary that owns workspaces; the dedup and chunk-key domain. |
| **Workspace** | A named file tree a machine works in. |
| **Lineage** | A workspace and all its forks. They share metadata nodes and one metadata key. |
| **Branch** | A mutable pointer to the latest snapshot on a line of history. Each machine works on one branch. |
| **Snapshot** | An immutable root of the metadata tree, atomic across the whole workspace. The API calls its ID `fs_id`. |
| **Runner** | A `dwfsd` instance that mounts workspaces: a Linux host (for its microVMs), a macOS VM on a Mac host, or an operator's Mac. |
| **Lease** | A time-limited, epoch-numbered grant to mount a branch read-write (RW) or a snapshot read-only (RO). |
| **Portable** | A snapshot whose packs, manifest and snapshot object are uploaded, so it can be resumed anywhere. |
| **Checkpoint link** | A row tying a thread's log entry to the snapshot a machine's tool call produced (§14.5). |

### 13.2 What runs where

`dwfsd` is a role of the `anastrod` binary (§16.1). It runs on runners, never on control-plane nodes unless a node is converged (§2.3). The control plane's catalog, lease and GC services are keyless; workspace keys are held only by `keyd` (§13.13) and released to runners with a valid lease.

```mermaid
flowchart LR
    subgraph CP["Control plane"]
      API["apid · dwfs/1"]
      SCH["schedd · GC, repack, usage"]
      KEYD["keyd<br/>key provider"]
      PG[("Postgres catalog")]
    end
    subgraph LX["Linux worker or converged node"]
      D1["dwfsd on host"] -->|FUSE mount per machine| VFS["virtiofsd"] --> VM["microVM guest<br/>sees files only"]
    end
    subgraph MAC["Mac host · Tart VM"]
      D2["dwfsd in VM"] -->|NFSv3 loopback mount per machine| SB["Seatbelt sandbox"]
    end
    R2W[("workspaces bucket")]
    D1 & D2 -->|leases, CAS, locations| API
    D1 & D2 -->|packs via temp creds| R2W
    D1 & D2 -->|unwrap with lease token| KEYD
    D1 <-.->|iroh-blobs| D2
    API --> PG
    SCH --> PG
    SCH --> R2W
```

| Runner | Where `dwfsd` runs | Frontend | Notes |
| --- | --- | --- | --- |
| Linux worker / converged node | On the host, one per host | FUSE mount per machine, exported into the microVM with virtiofs (§13.15) | **Keys never enter the guest.** A compromised guest can read and write its own files but never sees the OCK or LMK. |
| Mac host | Inside each Tart VM | NFSv3 loopback per machine (§13.15) | Each Seatbelt sandbox's profile allows only its own mount path. |
| Operator's Mac | Locally | NFSv3 loopback | `anastroctl cluster fs mount <fs_id> <dir>` to browse (RO) or take over (RW) any workspace. |

All runners authenticate with the iroh key they enrolled with; on Anastro hosts that is the host agent's key.

What's built so far: **`anastrod dwfsd`** (`crates/dwfsd`), one per Linux host, for the host agent beside it. The host agent asks it, over HTTP on a root-only socket (`/run/anastro-dwfsd/dwfsd.sock`, `agent_proto::dwfsd`), to mount a machine's workspace (`PUT /v1/mounts/{machine}` with the machine's `WorkspaceSpec` and its workspace path), to checkpoint it (`POST /v1/mounts/{machine}/checkpoint`, with the thread's checkpoint link) and to unmount it (`DELETE /v1/mounts/{machine}?checkpoint=`); `GET /v1/mounts` is for adopting after a restart; `POST /v1/diff` and `POST /v1/read` compare and read snapshots for `Fs.Diff` and the file browser (§13.11). Each mount answers with its branch, epoch, committed head and a session ID that's new with every FUSE mount, and whether writes are paused or the lease fenced. `dwfsd` doesn't hold the host agent's key: two endpoints with one ID would confuse iroh's paths to it (and `machined`'s dials of `anastro/host/1` could reach `dwfsd`), and a key of its own would need an enrollment and grants of its own. Instead the host agent forwards `dwfsd`'s `dwfs/1` and `dwfs-key/1` requests over its own endpoint, from a root-only socket (`/run/anastro-hostagent/upstream.sock`: `/dwfs/1/…` and `/dwfs-key/1/…`, to the control-plane nodes its node proof names, the first that answers), so the runner `apid` and `keyd` see is the host agent's endpoint, the one the scheduler granted. `machined` starts `anastro-dwfsd.service` on a worker with `filesystem.enabled`; it runs as root in the host's mount namespace (its FUSE mounts are where `virtiofsd` shares them from, so no namespace sandboxing), with only `CAP_SYS_ADMIN` and `CAP_DAC_OVERRIDE`, `/dev/fuse` as its only device, no core dumps or swap, and `@system-service` and `@mount` system calls. Workstation mounts use the same engine through `anastroctl cluster fs mount` (§13.15). The macOS daemon selects NFSv3 on loopback inside each Tart guest, using its configured UID/GID and the same API, peer transport, journal, leases and upload recovery as the Linux runner.

### 13.3 Data model

**Blocks (file data)**

- File contents are split into **fixed 64 KiB blocks**, aligned to file offsets. Fixed blocks suit in-place page writes from databases and mmap users; content-defined chunking was rejected for v1 because it forces re-chunking on random writes and its dedup advantage applies mostly to small text files.
- Files of 4 KiB or less are **inlined** in the inode record. Sparse regions are holes and use no blocks.
- Blocks are packed into packfiles for upload and transfer (§13.8), never stored as individual objects.
- **Block ID** = `BLAKE3-keyed(K_id, plaintext)`, where `K_id` is derived from the Org Chunk Key (§13.13). This gives org-wide dedup without revealing content equality to anyone without the key.
- **Block key** = `HKDF(K_enc, block_id)`. Each block is encrypted with AES-256-GCM under its own key; because each key encrypts exactly one plaintext, a fixed nonce is safe.

**Metadata tree**

Metadata lives in a **prolly tree**: a content-defined, persistent B-tree. Snapshots are O(1), diffs between snapshots are O(changes), and unchanged subtrees are shared across snapshots and forks.

| Key | Value |
| --- | --- |
| `I/<ino>` | Inode record: type, mode, nlink, size, mtime/ctime/btime (ns), generation, layer tag, inline data or block-map pointer |
| `D/<dir_ino>/<name-bytes>` | Directory entry → `ino` |
| `N/<dir_ino>/<nfc(name)>` | Normalization index → canonical name bytes; only for non-ASCII names (§13.4) |
| `X/<ino>/<xattr-name>` | xattr value (≤ 64 KiB) |
| `B/<ino>/<block_index>` | Block reference `{block_id, block_key, len, pack_hint}` for files with more than a few blocks. `pack_hint` is `{pack_id, offset}` at write time; readers fall back to the location index if a repack moved the block. |

- Tree nodes are encrypted with the **Lineage Metadata Key** (§13.13) and addressed by the hash of their ciphertext.
- Block keys stored in the tree let a reader decrypt file data **without the Org Chunk Key**, so a read-only runner only needs the lineage key.
- Inode numbers are 64-bit, allocated monotonically per branch. Branches never merge in v1, so separate branches may reuse numbers safely.
- **Hardlinks** are second `D/` entries pointing at the same `ino`, with `nlink` incremented. Copy-on-write is per inode, so every link sees the same contents. Links never cross layers (§13.5), so an inode's links are all in a snapshot or none are.

**Snapshot objects and ref manifests**

- The **snapshot object** is encrypted with the lineage key, except for `snapshot_id`, `parent`, `epoch`, `state` and `format_version`, which the control plane needs.
- The **ref manifest** lists the IDs of nodes and blocks added or removed relative to the parent snapshot. These IDs are keyed hashes and reveal nothing about content; they let the control plane run GC and usage accounting without keys (§13.12).

**Format versioning.** Every snapshot carries `format_version`. Readers refuse unknown major versions; minor versions add only optional fields. The layer tag reserves `platform:<key>` values (§13.16).

What's built so far (`crates/dwfs-engine`): the whole data model. Every ID is 32 bytes, written as 64 lowercase hex digits wherever it's text (object names, manifests, the catalog): block IDs as above (`K_id` and `K_enc` are HKDF-SHA256 of the OCK), node IDs `BLAKE3(ciphertext)`, pack IDs `BLAKE3(pack)`, and snapshot IDs a BLAKE3 derive-key hash over the parent, epoch, format version, manifest bytes and encrypted body. Tree nodes are encrypted with AES-256-GCM under an LMK-derived key with a synthetic nonce (a keyed hash of the plaintext), so equal nodes keep equal IDs. Node boundaries come from a keyed hash of each key (average fan-out 32; a node also ends at 64 KiB). Keys are a tag byte (`I`, `D`, `N`, `X`, `B`) and big-endian inode numbers and block indexes; records are postcard with a leading version byte, and decoders ignore appended fields. Directory entries hold `{ino, kind}`; directory inodes also hold their parent and name, for `..` and for exclusions by path. Files of up to 4 blocks keep their block list in the inode record; bigger ones use `B/` entries. An interior node's child reference carries a location hint like `pack_hint`, written as "same pack" when the child is in its parent's pack. `snap/<snapshot_id>` is `DWFSSNAP` and three length-prefixed parts: a JSON header (`format_version` `"1.0"`, `snapshot_id`, `parent`, `epoch`, and `state`, always `sealed` in the object), the JSON ref manifest (`nodes_added` as `[{id, len}]`, `nodes_removed`, `blocks` as `[{id, len, refs}]` with the net change in references to each block, and `packs`: every pack holding an entry the snapshot adds), and the encrypted body (root, next inode number, org, lineage, branch, prefetch hints). `SnapshotObject::parse` reads and checks one without keys. Property tests check the tree against a map model, that its root depends only on its contents, and that the manifests along a chain add up to exactly the nodes and block references reachable from its last root; a volume is checked against a model filesystem across checkpoints, restarts and fresh mounts of each snapshot. Not yet: `platform:<key>` layers (§13.16). The control plane reads these formats with the engine's own code (`dwfs_control::format` wraps `snapshot::SnapshotObject::parse`, `pack::Footer`, `pack::parse_index` and `pack::PackWriter`), so GC, reindexing, repacking and orphan adoption read exactly what runners write. GC sees a ref manifest as reference changes: a node added is +1, one removed −1, a block its net `refs`; a snapshot reaches the IDs whose sum along its ancestry is positive (`dwfs.manifest_entries.refs`, migration 0010). A test drives real volumes through random histories with blocks shared across and within files, sealing, uploading and committing each checkpoint, with GC passes (repacking, `grace` and `delete_after` at zero) in between, and checks every retained snapshot reads back from a fresh read-only mount exactly as written.

### 13.4 Namespace semantics

| Area | Rule |
| --- | --- |
| **Case** | Case-sensitive and byte-exact on every platform. On macOS, NFS presents a case-sensitive volume. `anastroctl cluster fs export <fs_id> <dir>` checks for case collisions when the target is case-insensitive and fails unless `--rename-collisions` is passed. |
| **Unicode** | Names are stored exactly as given. On create, link or rename of a non-ASCII name, the engine checks `N/<dir>/<nfc(name)>` and fails with `EEXIST` if another byte form exists. Lookups stay byte-exact, then retry through the normalization index, so a Mac app sending NFD finds a file created as NFC. ASCII names skip the index. |
| **Ownership** | No uid/gid stored; every file reports the mounting user. Mode keeps the `0777` bits; setuid, setgid and sticky are cleared. `chown` to the mounting user succeeds, to anyone else fails with `EPERM`. ACLs and `chflags` fail with `ENOTSUP`. |
| **Timestamps** | mtime, ctime, birthtime at nanosecond precision. atime is not tracked (reports mtime). ctime is engine-set. |
| **xattrs** | Canonical storage uses macOS-style names; Linux exposes them as `user.<name>` and rejects other namespaces with `ENOTSUP`. Values are capped at **64 KiB** (`E2BIG`). `com.apple.quarantine` and `com.apple.provenance` are stripped from snapshots; the live mount keeps them until remount. |
| **Special files** | Unix sockets and FIFOs live in the ephemeral layer: usable live, never persisted. Device nodes: `mknod` fails with `EPERM`. Symlinks are stored as bytes and never resolved by the engine. |
| **Locking** | macOS: locks are local to the client kernel, coherent on that host. Linux: FUSE delegates to the kernel's local lock manager. Cross-runner coherence is unnecessary with a single writer. |

**AppleDouble translation (macOS / NFSv3).** NFSv3 has no xattr operations, so macOS writes `._<name>` sidecar files. `dwfsd` intercepts them:

| Client operation | Engine behavior |
| --- | --- |
| CREATE/WRITE `._X` | Buffered; on close, COMMIT or 1 s idle, parsed as AppleDouble. FinderInfo and embedded attributes become `X/<ino(X)>/…`; the resource fork becomes `com.apple.ResourceFork`. Nothing is stored as a file. |
| LOOKUP/READ `._X` | An AppleDouble blob is synthesized from X's xattrs; `ENOENT` if X has none. |
| READDIR | `._*` entries are never listed. |
| REMOVE `._X` | All of X's xattrs are cleared. |
| RENAME `._X` | Follows X; xattrs move with renames of X. |
| `._X` without X | Treated as junk in the local layer. |

Linux mounts never see `._*` files.

What's built so far: byte-exact names and the normalization index (a non-ASCII name whose NFC form is ASCII, such as the Kelvin sign, is also checked against that ASCII name), ownership (`chown` to anyone but the mounting user is `EPERM`), mode bits, nanosecond timestamps, xattrs with the 64 KiB cap and the Linux `user.` mapping (`names::xattr_from_linux`), quarantine and provenance xattrs kept in the ephemeral layer, symlinks, FIFOs and sockets, hardlinks, and unlinked-but-open files, which move to the ephemeral layer until their last release. A directory's stored link count counts only subdirectories in its own layer, and the live mount adds its local ones, so a snapshot never counts a local directory. Not yet: AppleDouble translation and the `fs export` case-collision check. Locks stay with the frontends (in the client kernel).

### 13.5 Layers, exclusions and `.dwfs.toml`

Every inode carries a layer tag:

| Layer | Persisted locally | In snapshots | Used for |
| --- | --- | --- | --- |
| `shared` | ✅ | ✅ | Normal workspace files |
| `local` | ✅ (survives daemon restart) | ❌ | Junk, regenerable dirs, secrets |
| `ephemeral` | ❌ | ❌ | Sockets, FIFOs |
| `platform:<key>` | ✅ | ✅, selected per platform | **Reserved** (§13.16) |

**Rule precedence**

1. **Platform junk** (local, cannot be overridden): `.DS_Store`, `.Spotlight-V100/`, `.Trashes/`, `.fseventsd/`, `.TemporaryItems/`, `.nfsXXXX` silly-rename files, orphan `._*` files.
2. **Workspace config** `.dwfs.toml`: may add exclusions or re-include platform defaults.
3. **Platform defaults** (local, overridable): `node_modules/`, `.venv/`, `venv/`, `__pycache__/`, `target/`, `.next/`, `.turbo/`, `dist/`, `build/`, `.gradle/`, `DerivedData/`.
4. **Secrets** listed in `.dwfs.toml`: always local, cannot be re-included.

Exclusion is evaluated by path at create and rename time: renaming into an excluded path moves the inode to `local`, renaming out moves it to `shared`. `.dwfs.toml` itself is always shared and versioned.

```toml
# .dwfs.toml — lives in the workspace root
format = 1

[exclude]
add     = ["coverage/", "*.log"]
include = ["dist/"]                                # re-include a platform default

[[rebuild]]                                       # runs on resume and after rollback if `when` files changed
name    = "deps"
when    = ["package-lock.json", "pnpm-lock.yaml"]
run     = "pnpm install --frozen-lockfile"
timeout = "10m"

[[secret]]                                        # declares what the code needs; the project
name = "STRIPE_KEY"                               # binds it to a 1Password item (§19.5)
env  = "STRIPE_KEY"

[[secret]]
name = "app-env"
path = ".env"                                     # written to the local layer, never snapshotted
mode = "0600"

[[service]]                                       # restarted on resume, move and rollback
name  = "web"
run   = "pnpm dev"
ready = { tcp = 3000 }
```

**Rebuild cache.** Each runner caches the directories a `[[rebuild]]` hook produced, keyed by project, the hash of the hook's `when` files (lockfiles) and the platform, and evicts them LRU. On resume, rollback or move to a host that has a matching entry, the cached directories are cloned into the local layer instead of re-running the hook.

**Secret injection.** `[[secret]]` entries only declare names and how they're delivered; the project binds each name to a 1Password item. On every start and resume, the host agent receives the machine's resolved values from the control plane and delivers them before handing control to the machine: env secrets to the processes started on the machine, file secrets into the local layer with their mode (§19.6). A machine token for the inference gateway (§17.4), where the project allows one, reaches the machine's processes the same way, as `OPENAI_API_KEY` and `ANTHROPIC_API_KEY` beside their base URLs. On an operator's Mac, `anastroctl cluster fs mount` can resolve the same bindings through the local 1Password app instead.

What's built so far: parsing `.dwfs.toml` (`workspace::WorkspaceConfig`, the whole format above) and the layer rules, evaluated at create, link and rename. Renaming a directory across layers moves its subtree, re-evaluating the rules below it. Patterns are gitignore-like: a trailing `/` matches only directories, a `/` elsewhere anchors to the root, and `*` doesn't cross `/`. A `.dwfs.toml` that doesn't parse is logged and the defaults apply. Hardlinks never cross layers: `link` between layers, or renaming a file with several links into another layer, fails with `EXDEV`, and tools fall back to copying. `.dwfs/` in the workspace root is always local: the runner's notes on the local layer it sits in. Secret delivery is §19.6's.

What's built so far, of the hooks (`crates/hostagent`, `hooks`): after every boot of a machine (create, resume, a restart, and a restore or rollback, which remounts on a new branch and so boots again), the host agent reads `.dwfs.toml` from the workspace mount and runs each `[[rebuild]]` hook in the guest (`bash -lc` in `/workspace`, with the machine's env and secrets, under its `timeout`, 10 minutes by default) whose `when` files' hash isn't the one `.dwfs/rebuilt.json` notes for it; a hook that succeeds is noted there, one that fails is logged and runs again at the next boot. The note lives in the local layer it describes, which is per branch on a runner, so after a restore (a new branch, with a fresh local layer) or on another host the hooks run again, and after a restart or a resume on the same host and branch only those whose lockfiles changed do. Commands wait for the hooks (terminals don't), so the first one after a rollback sees what they rebuilt. Then each `[[service]]` starts in the background as a command session of its own, which the guest agent keeps after the call that started it ends, as it keeps any command across a live move (a command's leftover background processes die with it, so `nohup` from a command can't start one; logging to `/var/log/anastro/<name>.log` in the guest), and its `ready` check (`tcp` or `http`) is waited on for up to 2 minutes and logged; a boot leaves nothing of the services it had, so this is their restart. `just kvm-e2e` checks it on real machines (§16.3). Each service now runs under a supervisor inside the guest, which restarts it after every exit with backoff from 1 to 30 seconds, reset after a minute of running. The supervisor survives a host-agent restart and stops with its VM. Not yet: the rebuild cache.

### 13.6 Local I/O

- **`fsync` means locally durable.** NFS `COMMIT` and FUSE `fsync` call `fsync` (`F_FULLFSYNC` on macOS) on the journal before acknowledging. NFS `UNSTABLE` writes are acknowledged once in the journal buffer; `FILE_SYNC` waits for durability.
- **Reads** come from the dirty tree, then the block cache, then a remote fetch of the needed block plus up to 1 MiB of read-ahead for sequential access, verified against the BLAKE3 ID after decryption. Linux uses FUSE passthrough for clean, fully cached files where the kernel supports it.
- **Cache:** LRU by block, capped at 20% of free disk (at least 10 GiB) by default. Dirty, not-yet-uploaded and working-set blocks are pinned. Cache blocks are encrypted at rest with a key from the OS keychain (macOS) or the host's TPM-sealed `STATE` partition (Anastro hosts).
- **Runner state** lives outside any mount: `/var/lib/anastro/dwfs/` on Anastro hosts (on the worker's VM disk), `~/Library/Application Support/anastro/dwfs/` on macOS, excluded from Time Machine and Spotlight.

What's built so far: a mount's state is `<state>/volumes/<branch>/`, a journal and per-inode data files holding dirty blocks and local-layer contents, and `<state>/orgs/<org>/`, holding packs sealed or fetched here, snapshot objects, and the ciphertext cache (LRU by size). The journal records every metadata change and which blocks of the data files hold data; `fsync` syncs the file's data file and then the journal, a restart replays it (local layer included), and a seal's `Sealed` record is its local commit point. Reads come from dirty data, then decrypted blocks in memory, local packs, the disk cache, the hinted remote pack and the location index, with up to 16 blocks of read-ahead for sequential reads, fetched as one range read per pack. A block is verified by its AEAD tag under the block key from the tree, and against its ID when the runner holds the OCK. The filesystem API is synchronous (FUSE threads, or `spawn_blocking` from the NFS server) and blocks on remote fetches. `dwfsd` keeps its state at `/var/lib/anastro-vms/dwfs` (on the machines' disk), and caps the disk cache at 20% of the free space there, at least 10 GiB, unless `--cache-bytes` says otherwise. A data file stays open per dirty inode until it's synced, so `dwfsd` raises its open-file limit to the hard limit (the unit sets 1,048,576). Not yet: at-rest encryption of the data files (dirty data and local-layer files are plaintext on the runner's disk; the cache holds only ciphertext), pinning the working set, and FUSE passthrough.

### 13.7 Snapshots, checkpoints, leases and moves

**Lifecycle**

```mermaid
stateDiagram-v2
    [*] --> Open: branch head mounted RW
    Open --> Sealed: checkpoint (flush barrier + seal)
    Sealed --> Portable: uploaded + head CAS + checkpoint link
    Sealed --> Orphaned: CAS fails (writer fenced)
    Orphaned --> Portable: adopted onto a branch
    Orphaned --> Collected: orphan retention expires
    Portable --> Unreferenced: no retention root (§13.11)
    Unreferenced --> Collected: exclusive packs tombstoned, deleted after delete_after
    Collected --> [*]
```

- **Open** is the live writable tree. **Sealed** snapshots exist only on the runner that sealed them (and peers that fetched them). **Portable** snapshots are durable in R2.

**Checkpoint protocol (flush barrier)**

1. **microVM machines only:** the host agent asks the guest agent (over vsock) to `syncfs()` the virtiofs mount and waits; a guest that doesn't answer within the timeout fails the checkpoint rather than producing an inconsistent snapshot.
2. `dwfsd` flushes the mount (`syncfs()` on Linux, `sync(2)` on macOS) and the journal.
3. The tree is sealed: a new root, a ref manifest, a snapshot object.

- **Latency budget:** p50 ≤ 20 ms and p99 ≤ 250 ms for flush plus seal (upload excluded). A slow flush still waits, because correctness comes before latency; slow checkpoints are recorded as `checkpoint.flush_ms` with the top dirty inodes.
- **Crash consistency:** a sealed snapshot is equivalent to a power cut at that instant. Background writers (dev servers, databases) get crash-consistent state.
- `sync(2)` on macOS flushes every filesystem on the host; acceptable for v1.

**Replication**

`dwfsd` runs the head CAS (step 4) as soon as the seal is done, so a checkpoint answers without waiting for an upload, and steps 1 to 3 and 5 follow in the background, in commit order. The head may then be Sealed rather than Portable; a forced move resumes from the last Portable snapshot (§13.9's rewind), which is what the portability lag below measures.

1. Pack the blocks and nodes in the ref manifest that the store lacks (found through the location index) and upload the packs, each through a presigned PUT URL from `apid` (§12.3). The final pack is closed at seal time even if small.
2. Register the new locations.
3. Upload the ref manifest and the snapshot object.
4. **One Postgres transaction:** compare-and-swap the branch head `CAS(branch, expected_parent, epoch) → snapshot_id`, and, for a call from a thread, write its checkpoint link (§14.5).
5. Mark the snapshot **Portable**.

Uploads are idempotent and resumable because objects are content-addressed. Snapshots upload in order: a child never becomes Portable before its parent.

**Leases and fencing**

- Every head CAS includes the epoch, so **a fenced writer's CAS always fails**. Its unuploaded sealed snapshots become **Orphaned**: a recoverable side branch, never silently lost.
- Lease timing comes from `[filesystem.leases]` (§4.2). A runner that can't renew for `pause_after` pauses the machine and makes the mount read-only until it renews or learns it has been fenced.
- **Read-only leases** can be granted on any Portable snapshot to any number of runners. An RO mount rejects writes with `EROFS`.
- **Migration 0044 upgrade note:** the migration releases every RO lease created before grant-generation fencing; active readers reacquire automatically. It cannot recall temporary object-store credentials already issued by an older release. For an immediate cutoff during a security rollout, revoke those sessions at the storage provider or keep the affected grants disabled until the old credentials' maximum lifetime has passed (at least 15 minutes for an old S3 STS session).
- **Time travel:** mounting an older snapshot read-write creates a new branch from it, under a new epoch, and the frontend remounts so no stale kernel caches survive. Thread rollback and fork, and `Machine.Restore`, use exactly this (§14.7).

**Moves**

A move is `Machine.Move(m_id, selector)`; the scheduler picks the target host and the two runners' `dwfsd` instances hand off.

- **Graceful move:** the old runner checkpoints and releases; the new runner acquires and mounts. The handoff completes when **either** the snapshot is Portable **or** the new runner has verified it holds every referenced pack, fetched directly from the old runner over iroh. In the second case, **upload duty transfers with the lease**: the new writer finishes uploading before any of its own snapshots can become Portable. The old runner keeps serving packs until the handoff is confirmed.
- **Prefetch hints:** each snapshot records the inodes read or written since its parent; the new runner fetches those first, then the rest in the background at lower priority than demand reads.
- **Live move** (a running microVM machine, §9.6): the machine keeps running, so the old runner neither checkpoints nor unmounts. While Cloud Hypervisor copies the guest's memory, the new runner fetches the open tree's packs and journal from the old runner over iroh, the same way as above. In the final pause, with the guest stopped and nothing in flight, the old runner seals the open tree (no flush barrier is needed: the guest's dirty pages are in the memory being moved), hands over the sealed tree; the new runner acquires the lease under a new epoch and mounts it at the same path, and the two `virtiofsd`s move the device's state (§13.15), so the guest's inodes and open files stay valid. Upload duty transfers with the lease, as in a graceful move. The seal counts towards `max_pause`; its p99 budget (250 ms) fits.
- **Forced move** (old host `Lost`, §17): the new runner waits for the lease to expire and acquires at the last Portable snapshot. Pi Durable resumes from the latest checkpoint whose snapshot is Portable.
- **Portability lag:** after large writes from a slow uplink (a Mac at home), Portable can lag by minutes. Runners report `portability_lag_seconds`, and the UI shows how far back a forced move would resume ("if this host dies, auth-repro resumes 6 min back"). Planned moves never lose work: they always use the graceful handoff above, pulling unuploaded packs straight from the old host.

What's built so far (`crates/dwfs-control`, the catalog's side): an RW lease bumps its branch's epoch under the branch's row lock, so no two RW leases share an epoch (a unique index backs it), and fences the holder before it; while one runner's lease is unexpired, another's `AcquireLease` fails with its expiry. A runner leases a workspace's branches or snapshots only once the scheduler has granted it the workspace (`dwfs.grants`, `catalog::grant`; an RO grant allows RO leases only). RO leases carry the grant's generation. Each renewal and use rechecks that the same generation is active and unexpired; revocation advances the generation and releases its RO leases in one transaction. Migration 0044 invalidates every pre-generation RO lease, so operators should expect readers and `Fs.Diff` jobs active during the upgrade to reacquire. No manual cleanup is needed. A forced move is a takeover from a lease that expired without being released (`catalog::fence_branch` expires it at once, for a host that is `Lost`): the new writer's head rewinds to the last Portable snapshot, and the snapshots skipped become Orphaned, adoptable if their runner comes back and uploads them. A graceful move is release, then acquire, and keeps the head. An RW lease renews after it expired as long as no newer lease took the branch; an expired RO lease does not. `MarkPortable` refuses a snapshot whose parent isn't Portable and, given store access, one whose object isn't uploaded; it emits `snapshot.portable`. Not yet: provider hints from mounts (sealers and `ReportProvider` record them), prefetch hints, `portability_lag_seconds`.

What's built so far: the engine's side of a checkpoint. `Volume::checkpoint` syncs the journal and seals under the volume's write lock, so a snapshot is the tree between two whole operations: dirty blocks become blocks in packs (in the order files were first written; a block the runner already holds in a local pack is reused), the shared overlay is applied to the tree, and the snapshot object is written. A tree with no changes returns its head. `Store::upload` does replication steps 1 and 3 (each pack the manifest lists that the store lacks, then the snapshot object, through an `ObjectSink`: the store directly, or presigned PUTs) and returns the locations to register; it refuses a snapshot whose parent isn't in the store yet. After a restart, `Volume::local_head` tells `dwfsd` which head a runner's local state is at; mounting another head, or a new branch, starts from that snapshot with fresh local state. `set_paused` makes a mount read-only. Sealing a small change on a 20,000-file tree takes 32 ms p50 and 99 ms p99 in a debug build on an M4 Max, fsyncs included. Not yet: sealing large dirty trees without holding the write lock throughout.

What's built so far, the runner's side (`dwfsd`, §13.2): a mount takes an RW lease on the branch (`AcquireLease`), unwraps the LMK and OCK the lease carries through `keyd` (`dwfsd`'s `KeyProvider`), reads the store with the lease's read-only credentials (renewed with the lease; a `local` store's directory for single-node clusters) and the location index (`LookupLocations`), and mounts the head with FUSE. A checkpoint is the flush barrier (the host agent's guest `sync` first, §14.5; then `syncfs()` on the mount root, which makes the kernel write back what its writeback cache holds), `Volume::checkpoint`, and the head CAS with the checkpoint link (`CommitSnapshot`); a checkpoint with nothing changed commits nothing new but still sends the link with the head. A background task then uploads each committed snapshot's packs and object through `PresignPuts` URLs (`file://` for a `local` store), registers its locations and marks it Portable, in commit order, retrying with backoff. The lease renews every `renew_every`; after `pause_after` without a renewal the mount is read-only (`EROFS`) and the host agent pauses the machine (Cloud Hypervisor `vm.pause`, when it sees the mount paused) until one succeeds, and a fenced lease (a `409` on renewal, or a CAS that answers `fenced` or `conflict`) leaves it read-only for good and fails further checkpoints with `409`. An unmount flushes and detaches the frontend before the final checkpoint, and keeps the lease until uploads finish or the scheduled target acknowledges a verified peer handoff; mounting the same branch again meanwhile takes the volume back. If upload retries exhaust their drain window, the lease expires without a graceful release, preserving forced-takeover rewind semantics. A fresh mount fetches the head's prefetch hints (`Volume::warm`) in the background. After a restart, local state that is ahead of the branch head (seals whose CAS never answered) is committed first, oldest first, under the new lease: `CommitSnapshot` and `MarkPortable` take a snapshot sealed at an earlier epoch from the runner that held every RW lease on the branch since, with no fence between (a reboot whose control plane went down with it seals at shutdown and can't commit until it's back), and the snapshots from the head back that aren't Portable are queued for upload; local state that isn't ahead of the head is dropped for the head. At shutdown each mount is sealed and committed, then unmounted; leases stay, for the next run. An unmount waits at most 5 s for the FUSE request threads: `virtiofsd`'s sandbox has a copy of the mount in its own mount namespace, which keeps the filesystem alive after the unmount on the host, so past that `dwfsd` aborts the connection (fusectl) rather than wait for the machine to stop; a running machine's guest then sees `ENOTCONN` until its host agent restarts it on a new mount. Its tests run the runner against a control plane in memory, and against `apid`'s `dwfs/1` and `keyd`'s `dwfs-key/1` on Postgres (real lease tokens and wrapped keys, uploads to a `local` store, another host mounting the head); `just kvm-e2e` runs it under real machines on a converged node and on a worker-only node, through the host agent's upstream socket to `apid` and `keyd` (on the other node, for the worker, §16.3).

What's built so far of moves: the live move, the default for `Machine.Move` (§13.11) and drains (§9.6), and the graceful one (`--graceful`, or once live moves failed and the move may stop the machine). Live: `schedd` picks the target as below, in the source's migration group, holds its room, grants it the workspace, and names the attempt (new each time) to the source's host agent as `migrate` and to the target's as `incoming`, each with the other's endpoint. The source dials the target on `anastro/migrate/1` with what the machine is (its slot and tap, its disk's size, its directory and the guest image it booted, all of which the target must have the same of); the target makes its directory, tap and an empty sparse disk and starts a `cloud-hypervisor` receiving, and one framed stream then carries the machine's own disk (its chunks with data, copied while it runs) and Cloud Hypervisor's migration, which the source's `send-migration` makes to a Unix socket its host agent passes on: the guest's memory, copied while it runs until the rest fits in the pause Cloud Hypervisor aims for (a third of `max_pause`, at most 300 ms), then, paused, the rest and the VM's state, `virtiofsd`'s with it (§13.15). The source's host agent holds that state back for the switch-over: the disk's chunks that changed (all of its data read again and hashed), then the workspace: `dwfsd` makes everything Portable while the machine still runs and, in the pause, seals and commits what's left, stages and verifies it on the target or uploads it to Portable, then releases the lease (`POST /v1/mounts/{machine}/handover`, its mount kept read-only until it's dropped); the target's `dwfsd` leases the branch under a new epoch and mounts the head at the same path, its `virtiofsd` starts on it, and the state goes on. The branch's local state goes on the same stream, so the moved machine's processes find the local layer (`node_modules/`, `target/`, declared secrets) and what wasn't sealed in place: its journal and data files, copied after the disk while the machine runs (`POST /v1/mounts/{machine}/local-state`, the engine noting the data-file blocks written from then on), and in the pause, after the handover, those blocks and the journal's tail. The target's `dwfsd` stages the chunks (`PUT /v1/local-state/{branch}`) and the mount (`staged`) puts a complete copy in place and resumes it; an incomplete one is dropped, and the mount starts from the head. A target whose `101` doesn't say `anastro-migrate-local-state` (an older host agent) gets none. The pause is measured from the last memory copy to the target's answer to `Complete`; past `max_pause` before the workspace is handed over, the move is called off, and after it, it's reported (`last_move.pause_ms`, and `over_max_pause` in `machine.moved`). The first heartbeat that reports the attempt done, from either host, puts the machine on the target; the source drops what's left of it. An attempt that fails leaves it running on the source (Cloud Hypervisor resumes it), unless it failed after the workspace went, when the source boots it again on a fresh mount; one neither host reports on in 15 minutes, or whose target isn't ready, fails. Tested in process with a stand-in Cloud Hypervisor speaking its migration protocol (memory, disk and workspace carried over; a target that refuses), the handover against an in-memory catalog (uploads before the release, the target's lease under a new epoch) and the scheduling against Postgres; `just kvm-e2e` live-moves a machine between its nodes with a process in it counting on (§16.3). A bash call and a terminal open across a live move go on: the guest agent keeps them as sessions (§14.2), the source's host agent, finding its guest connection gone and the move through, ends each stream with how far it got (`moved`, with the offsets of what it sent, less what its scrubber held back; a `moved` frame on a terminal, whose output comes framed for this), and `apid` waits up to 2 minutes for the machine to run on another host, attaches to the session there from those offsets (`POST /v1/machines/{id}/exec/{session}/attach`, or the terminal again with `&session=&offset=`) and goes on. The call's SSE or JSON response and the terminal's WebSocket stay open; keystrokes meanwhile are held (up to 64 KiB); output the guest dropped meanwhile is a line in the call's output saying how much; the run's record moves to the new host, and signals and the call's checkpoint go to wherever the machine runs then (a signal reaching a host with no stream of the command goes to the guest's commands directly). A session the new host's guest doesn't have (410: it was restarted) leaves the call interrupted, and it isn't run again. Tested with the stand-in Cloud Hypervisor (a command counting on and a terminal carried from one host agent to the other, the output whole and once), through `apid` with fake hosts (a bash call and a terminal streaming through a move, the command run once, output dropped while no host held it said so), and `just kvm-e2e` streams a bash call through the first live move and keeps a terminal open through the second (its output whole and once, the same shell after). Graceful: the scheduler picks the target first, while the machine runs: a move waits, the machine running where it is, until a host it may land on has room, and holds that room from then on (a moving machine counts against its target's capacity). Then the handover: the machine is pending, so its host stops it (the guest powers off), and `dwfsd` checkpoints and unmounts the workspace and releases the lease once uploads finish or the target has verified the peer handoff; meanwhile the machine waits ("waiting for <node> to hand over its workspace"). Once no ready runner holds the branch, `schedd` places it on the target, which gets the grant, acquires the RW lease under a new epoch, mounts the head and boots it; the old host drops the machine and its disk. A host lost mid-move is the forced move (fenced, then the last Portable snapshot). `just kvm-e2e` moves a machine between its two nodes and back with what the guest wrote, committed or not (§16.3). Peer handover now stages the target before release. A temporary RO transfer lease is issued only to the scheduler's RW-granted target of the current branch head. The target verifies and fsyncs the head's tree and blocks and each unuploaded snapshot's upload inputs, then acknowledges; its next RW mount takes over replication. If staging fails, the source retains upload duty and uses the Portable handoff. Not yet: ordering the prefetch fetches below demand reads (they run side by side), `ReportProvider`, `portability_lag_seconds` and `checkpoint.flush_ms` as metrics (they're log fields).

### 13.8 Packfiles, repacking and peer transport

**Packfiles**

- **Pack ID** = `BLAKE3(pack bytes)`; the same ID is the object key and the iroh transfer hash.
- **Verified range reads:** BLAKE3's tree structure lets a reader verify any byte range against the pack ID, so a single 64 KiB block can be fetched from R2 or an untrusted peer and checked before decryption.
- **The pack index is plaintext** but holds only keyed-hash IDs, kinds, offsets and lengths, so the control plane can repack without keys. The pack ID protects its integrity.
- **Locality:** the replicator writes entries roughly in the order files were touched, so the prefetch working set sits in few packs.
- **Size:** `[filesystem] pack_size` (target ~12 MiB, max 16 MiB) balances request count against repack churn.

**Repacking** (by `schedd`, keyless): a pack is repacked when live bytes fall below `min_live_ratio` (50%) or when it is small and old (below 1 MiB, older than 1 day). Live entries' ciphertext is copied into a new pack, the location index is updated in one transaction, and the old pack becomes **superseded**. Superseded packs are deleted after `delete_after`, like tombstoned ones (§13.12), so a catalog restored to before the repack still finds them. Readers with a stale `pack_hint` succeed until then, and fall back to the location index after.

**Peer transport (iroh)**

- Runners serve complete ciphertext packs and snapshot objects over `dwfs-peer/1`, HTTP on iroh, only after checking the peer's signed token and live lease, grant generation, writer epoch and org online. Complete objects are checked against their IDs before ranges are used. This implementation verifies whole objects rather than `iroh-blobs` range proofs.
- **Provider hints:** the control plane records which runners recently sealed or mounted each snapshot and returns them with the snapshot. It never carries pack data.
- **Source selection** for every pack read: (1) LAN peer, (2) R2, (3) WAN peer, only for packs not yet in R2. Requests are hedged: if the first source hasn't answered within `hedge_after` (~50 ms), the next starts, and the first verified response wins.
- When hole-punching fails, the cluster's relays (§11.3) carry the traffic; they see only QUIC-encrypted ciphertext.
- **Portable still means durable in R2.** Peers are a cache and never count toward durability.
- **Connectivity:** leases need the control plane and key unwrap needs the key provider, so every runner needs a path to the control plane (direct or relayed), even for a LAN move. Only data transfer goes direct.

What's built so far: repacking, in each GC pass (§13.12). Packs whose live bytes fall below `min_live_ratio` of their size, and small old ones (`[filesystem.repack]`; at least two of them, since rewriting one dense small pack gains nothing), are grouped oldest first into new packs of up to `pack_size.target`; only live entries are copied, the new pack is written with the store's root credentials, and the location index moves to it in the transaction that marks the old packs superseded. Not yet: peer transport.

What's built so far: the pack format: `DWFSPAK1`, the entry ciphertexts, then an index of 45-byte entries (`kind` (1 block, 2 node), `id`, `offset` u64, `len` u32, little-endian) and a 24-byte footer (index offset, count, version, `DWFSIDX1`), so the index takes two range reads from the end. A seal closes its block packs before writing nodes, so leaves carry the block packs' IDs; a small seal writes two small packs. `pack::repack` copies the live entries of packs into new ones without keys and returns their new locations; readers whose hints went stale fall back to `LookupLocations`. Range verification against the pack ID isn't built: each entry is verified by its node ID or AEAD tag instead. Not yet: peer transport and hedged source selection.

### 13.9 Catalog in Postgres

All DWFS control state lives in the built-in Postgres, in a `dwfs` schema owned by `apid`:

| Table | Holds |
|---|---|
| `orgs` | Org ID, key provider reference, wrapped OCK |
| `lineages` | Lineage ID, org, wrapped LMK |
| `workspaces`, `branches` | Branch head, **epoch**, parent lineage |
| `snapshots` | ID, parent, epoch, state (`sealed` / `portable` / `orphaned`), `format_version`, ref-manifest key, prefetch hints |
| `leases` | Mode, epoch, runner iroh endpoint ID, expiry |
| `locations` | `block_or_node_id → {pack_id, offset, len}` per org |
| `packs` | Pack ID, size, live bytes, state (`live` / `superseded` / `tombstoned`), state changed at |
| `pins`, `retain_sets` | User pins; retain sets published by Pi Durable deployments outside Anastro (§13.11) |
| `provider_hints` | Which runners recently sealed or mounted each snapshot |

The head CAS is a single statement, run in the same transaction as the lease check and the checkpoint link:

```sql
UPDATE dwfs.branches
   SET head = $new_snapshot, updated_at = now()
 WHERE id = $branch AND head = $expected_parent AND epoch = $lease_epoch
RETURNING id;          -- zero rows = conflict or fenced writer
```

**Validation:** with `filesystem.enabled` on an HA cluster, `postgres.synchronous` may not be `"off"`. An asynchronous failover could lose an acknowledged CAS, and fencing depends on CAS results never being rolled back.

What's built so far: migration 0006 creates the `dwfs` schema: `orgs` (with `key_provider` and `wrapped_ock` for `keyd`), `lineages` (`wrapped_lmk`), `workspaces`, `branches` (head, epoch, `forked_from`, `retired_at`), `snapshots` (state, `format_version`, `manifest_key`, commit order, and GC's columns), `grants`, `leases`, `packs` (`live`, `superseded`, `tombstoned`, and `deleting` while GC removes one), `locations` (one per 32-byte ID per org), `manifest_entries` (ref manifests as GC read them), `pins`, `retain_sets`, `provider_hints`, `usage`, and a one-row `state` (restores and the last GC pass). The CAS is the statement above with the lease check inside it: the lease named must exist, hold the branch's epoch and belong to the caller, so a lease the catalog doesn't know (after a restore, §13.14) fails too. The validation above is built.

### 13.10 The `dwfs/1` API

Served by `apid` on every control-plane node over iroh, described in `api/openapi/dwfs.json` (§5.3). Callers are runners, authenticated by the iroh key their host agent enrolled with.

```
AcquireLease(branch | snapshot, mode)  -> lease token, epoch, read-only temp credentials, provider hints
PresignPuts([pack_id])                 -> one presigned PUT URL per pack (RW leases only)
RenewLease(lease)                      -> new expiry, refreshed temp credentials
ReleaseLease(lease)
CreateBranch(from_snapshot)            -> branch            # time travel / fork
CommitSnapshot(branch, expected_parent, epoch, snapshot_id, manifest_key, checkpoint_link?) -> ok | conflict | fenced
AdoptOrphan(snapshot_id, branch)       -> ok | missing_packs
RegisterLocations([{id, pack_id, offset, len}])
LookupLocations([id])                  -> locations         # dedup + stale pack_hint fallback
MarkPortable(snapshot_id)
GetSnapshot(snapshot_id)               -> public fields, state, provider hints
ReportProvider(snapshot_id)            # "I hold these packs" for peer fetches
PutRetainSet(workspace, publisher, seq, [snapshot_id])   # only for Pi Durable deployments outside Anastro
Pin / Unpin
Usage(workspace | org)              -> referenced, exclusive, tombstoned bytes
```

**Lease tokens** are signed with the cluster lease-signing key (secret `dwfs/lease_signing_key`) and bound to `{org, workspace, lineage, mode, epoch, grant generation, runner endpoint ID, expiry}`. The key provider verifies the token and caller endpoint. For an RO token it also checks the live lease and matching active grant generation in Postgres before every unwrap, so a token signed before revocation no longer authorizes the LMK.

What's built so far: `dwfs/1` is its own ALPN. `machined` forwards it to `apid` on a socket of its own (`/run/anastro-apid/dwfs.sock`), and `apid` serves every operation above, as `api/openapi/dwfs.json` describes (under `/v1/leases`, `/v1/branches`, `/v1/locations`, `/v1/snapshots`, `/v1/workspaces/{id}/retain-sets` and `/v1/usage`). Every iroh peer there is a `runner` principal (`x-roles: ["runner"]`); grants and lease ownership decide the rest, and a lease or snapshot the caller has no part in is a 404. There are no audit events: the catalog records what leases do. A lease token is `dwfs2.<claims>.<signature>` (base64url), Ed25519 over a domain prefix and the claims JSON, `{lease, org, workspace, lineage, branch?, snapshot?, mode, epoch, grant_generation, runner, iat, exp}`. The `dwfs2` prefix and `anastro-dwfs-lease/2` signature domain make older keyd processes reject current tokens, while current verifiers reject `dwfs1`; mixed-version requests fail closed during rollout. Once traffic reaches current `apid` and `keyd`, ordinary renewal replaces an existing token with `dwfs2`; the signing key and database need no repair or rotation. Each lease response carries the public key as `token_key`, and `dwfs_control::token::verify_for` is what `keyd` and peers check. `dwfs/lease_signing_key` is 64 hex characters, generated by `anastroctl cluster bundle init`; a node with `filesystem.enabled` needs it, and `machined` renders it for `apid` along with `[filesystem.leases]`. Where it differs from the list above: `PresignPuts` also takes snapshot IDs, since the snapshot object is uploaded the same way; `AdoptOrphan` moves the head under the caller's RW lease whatever the head is (the one it replaces stays in the branch's history), answering `ok` or `missing_packs`, and a fenced lease is a 409; `Usage` on `dwfs/1` is per workspace (org-wide usage is for operators). A commit with a `checkpoint_link` (`{thread, entry, machine}`, `entry` being `<conversation>/<task>` as the tool call sent it in `X-Anastro-Thread-Entry`) runs the CAS and writes the link into `threads.checkpoint_links` in one transaction (`catalog::LinkWriter`, which `apid` implements as `dwfs::ThreadLinks`); a malformed entry is a 400 and an unknown thread a 404. Migration 0010 makes `checkpoint_links.snapshot_id` a foreign key to `dwfs.snapshots`, so GC can't delete a snapshot row a link names. With the filesystem on, `machined` renders `filesystem.store`, `[filesystem]` and `[machines.history]` for `apid` and `schedd` (`dwfs_control::config::DwfsConfig`, `/run/anastro/<service>/dwfs.json`), with the store's root credentials copied under `/run/anastro/<service>/dwfs-secrets/` at their secret paths (mode 0640, group `anastro`). `apid` opens the store with `anastro_objstore` (`dwfs_control::store::Bucket` makes any named store a `dwfs_control::store::ObjectStore`) and mints with `objstore::Minter`, which implements `Credentials`: every lease and renewal carries read-only credentials for `<prefix>o/<org>/` (`TempCredentials`, now with `region` and `path_style`; for a `local` store `endpoint` is `file://<dir>` with no keys), and `PresignPuts` answers each pack and snapshot object with a URL and the `headers` it signs (`If-None-Match: *`, so it can't overwrite; 412 means stored). The engine's `PresignedSink` sends those headers (`Presigner::presign_with_headers`), takes a 412 as stored, and writes `file://` URLs only if nothing is there. A test leases, seals a real engine snapshot, uploads it through `PresignPuts`, registers, commits and marks it Portable (`apid` checking the object is in the store), then reads it back from a fresh read-only mount with the lease's credentials, on a `local` store and on RustFS. An `AcquireLease` answer also carries the lineage's wrapped LMK and, for an RW lease, the org's wrapped OCK (`wrapped_lmk`, `wrapped_ock`, base64 of what `keyd` stored in the catalog), which the runner unwraps with the token on `dwfs-key/1`. `dwfsd` calls `AcquireLease`, `RenewLease`, `ReleaseLease`, `PresignPuts`, `CommitSnapshot`, `RegisterLocations`, `LookupLocations`, `GetSnapshot` and `MarkPortable` (§13.7). A `local` store's directory is under `/var/lib/anastro-objects` on Anastro nodes, which `apid` and `schedd` (user `anastro`) may write under their `ProtectSystem=strict`: `apid` creates it, and a default ACL there keeps what `dwfsd` (root) uploads group `anastro`'s, so GC can delete it. User pins are `PUT`/`DELETE /v1/machines/{id}/pins/{fs_id}` and `GET …/pins`, for human project viewers. A user can remove only their own pins; cross-workspace snapshots still need visible project access. `anastroctl fs pin|unpin <fs_id> [--machine]` and `fs pins <machine>` manage them, as does the machine panel's snapshot list.

`RegisterLocations` uses a current RW lease as the capability to extend the org-wide location index. Org scope is intentional: object IDs use the org content key, and locations are shared across its lineages for deduplication and recovery. `apid` limits the request body, location count, pack count and aggregate bytes before catalog mutation. It then reads every named pack from that org's store prefix, verifies the complete pack against its BLAKE3 pack ID, parses its bounded index, and requires every submitted ID, offset and length to match exactly. Duplicate IDs, missing packs, malformed ranges and attempts to replace a live location reject the whole transaction; an exact retry is idempotent. Restore reindexing remains a separate root-credential path that derives locations directly from stored pack indexes.

### 13.11 Mapping to machines and threads; retention

Machines are the unit DWFS serves: each machine works on one branch through one mount (§14).

| API call | DWFS operation |
|---|---|
| `Machine.Create({fs_id?})` | `CreateBranch(fs_id)` (or a new lineage when empty), then an RW lease for the host the scheduler picked |
| `Bash(machine, cmd, commit = true)` | Run the command; on exit, checkpoint. `fs_after` is returned; when the call comes from a thread, the checkpoint link is written in the same transaction as the head CAS (§14.5). Portability arrives later as a `SnapshotPortable` event. |
| `Bash(…, commit = false)` | No checkpoint; changes accumulate until the next committing call |
| `Machine.Checkpoint(machine)` | Checkpoint without running a command |
| `Machine.SpinDown(machine)` | Checkpoint, release the lease and the host slot; the head snapshot stays |
| `Machine.Resume(machine)` | RW lease on the same branch for the host the scheduler picks; mount from the head |
| `Machine.Restore(machine, fs_id)`, thread rollback or fork | Checkpoint the current branch, release its lease, `CreateBranch(fs_id)`, acquire RW (new epoch), frontend remounts, `[[service]]`s restart and `[[rebuild]]` hooks run if their lockfiles changed |
| `Machine.Move(machine, selector)` | Graceful or forced move (§13.7) |
| `Machine.Destroy(machine)` | Final checkpoint, release lease; its snapshots follow the retention rules below |
| `Fs.Diff(a, b)`, UI file browser | Need the lineage key, so they run on a worker host under an RO lease (the machine's own host if it's running, otherwise any host), never on the keyless control plane. Results are cached per `(a, b)`, encrypted. |

**Retention.** A snapshot is alive if **any** of these references it:

1. **A thread checkpoint link whose entry is still reachable** in Pi Durable's log (not compacted away). Pi Durable decides a thread's history: when it compacts or prunes entries, `schedd` drops their links on its next pass, and that alone releases those snapshots. Entries abandoned by a rollback stay reachable as a side branch for `rolled_back_retention`, so a rollback can be undone.
2. **The machine's own history policy** (`[machines.history]`: the last 50 snapshots and the last 30 days by default), for every machine that hasn't been destroyed.
3. **A machine's head**, including stopped machines.
4. **A user pin.**
5. **An active lease** (RW or RO).
6. **The Orphaned state**, for `orphan_retention` (30 days), unless discarded or adopted sooner.

Because the checkpoint link commits in the same transaction as the head CAS, there is no window in which a sealed, committed snapshot is unreferenced; packs uploaded for a snapshot that never commits are protected by GC's `grace` (§13.12).

A Pi Durable deployment with its own database instead publishes retain sets with `PutRetainSet` and a monotonically increasing `seq`; a publication at or below the stored `seq` is rejected.

What's built so far: the roots are one query over the catalog (`gc::roots`): heads of branches not retired; per such branch, its last `keep_last` commits and those younger than `keep_age` (the history policy is per branch, and `catalog::retire_branch` is what `Machine.Destroy` calls); pins; unexpired leases; orphans younger than `orphan_retention`; every retain set's IDs; and what `schedd` adds (`GcOptions::extra_roots`, for the thread checkpoint links Pi Durable's log still reaches). One rule follows from deleting what isn't retained: a snapshot GC didn't find live at the org's last mark, and that isn't newer than it, never becomes a root again, because its packs may be gone. Pins, branches, forks and RO leases on it are refused, and retain sets or links naming it are ignored. Only `AdoptOrphan`, which checks every pack under the packs' row locks, brings one back.

What's built so far, on the machines' side (`apid` and `schedd`): with the filesystem on (`apid` has the lease-signing key), `Machine.Create` makes the machine's workspace in the transaction that inserts the machine: `catalog::create_workspace`, named `machine:<id>`, or `catalog::fork_workspace` from `from`, a snapshot of a machine in a project the caller can see, in the same org. The machine records its workspace and the branch it mounts (migration 0012), and its host's desired set carries them as `MachineSpec.workspace`. `schedd` keeps the catalog in line with the machines on every pass, level-triggered: the host a machine is placed on gets an RW grant on its workspace, and other hosts lose theirs once they hold no live lease; a branch whose live RW lease belongs to a runner other than its machine's host (a lost one) is fenced; a destroyed machine's branches are retired. Committing bash calls and `Machine.Checkpoint` (`POST /v1/machines/{id}/checkpoint`) ask the machine's host (`anastro/host/1`, §14.5); spin-down and destroy checkpoint first, as best effort, since `dwfsd` checkpoints again as it unmounts. `Machine.Restore` checkpoints a running machine, runs `CreateBranch(fs_id)` in its workspace and moves the machine onto the new branch under a new generation, so its host remounts (a running machine is `starting` until its host reports it running on the new branch, so a `bash` call meanwhile waits rather than reaching the VM on its way down); `GET /v1/machines/{id}/history` lists the snapshots committed on any branch of its workspace, newest first. Where it differs from the table: a restore leaves releasing the old lease to the host, which does it when the desired branch changes, and a restored machine's earlier branches stay unretired (their heads and history kept) until it's destroyed. A machine made with the filesystem off has no workspace and keeps its files on its host. Thread rollback and fork use the same steps (§14.7): a rollback restores each machine onto a new branch from its linked snapshot (any snapshot of the workspace's lineage, so a fork's copy can go back to its original's earlier ones), and a fork or a rollback whose machine went elsewhere forks a new machine's workspace from the snapshot. `just kvm-e2e` runs create, committing calls, spin-down, resume, history, restore, `from` and destroy against real machines, `dwfsd` and `keyd` (§16.3); `anastroctl machine exec` prints `fs_before` and `fs_after` on stderr, and `machine get` the workspace, branch and head. A restore's remount boots the machine again, so its `[[rebuild]]` hooks and `[[service]]`s run as after any boot (§13.5). `Machine.Move` is `POST /v1/machines/{id}/move` (`{selector}`: a host by node name or ID; none, any other host with room), for a running machine with a workspace: the graceful move of §13.7, its progress in the machine's `moving` (`from`, `to`, and why it waits); spin-down, resume and destroy call it off, and a machine with no workspace can't move (409). `anastroctl machine move <machine> [host]` waits until it runs on the new host. Migration 0017 adds `move_from`, `move_to` and `move_waiting` to the machine. Not yet: selectors by capability (a Mac, §13.15), live and forced moves through `Machine.Move`, and the history policy per machine rather than per branch.

What's built so far, of `Fs.Diff` and the file browser: `GET /v1/machines/{id}/diff?from=&to=&patch=&ignore_whitespace=&path=` (`to` defaults to the head; `path`, just that path's change) and `GET /v1/machines/{id}/files?fs_id=&path=&limit=&search=` (a directory's entries, or a file's first `limit` bytes, base64, 1 MiB by default and at most 16 MiB; with `search`, what's under the directory at any depth whose name contains it, ignoring case, or whose path below it does when it has a `/`, shallowest first, named by that path, at most 200, `truncated` past that or after 100,000 entries looked at) and `GET /v1/machines/{id}/files/grep?q=&fs_id=&case_sensitive=&whole_word=&regex=` (T3 Code's project content search: the lines of the text files at the snapshot that contain `q`, 1 to 256 characters taken as they are, ignoring case unless `case_sensitive`, as a whole word with `whole_word`, as a Rust `regex` with `regex` (a 400 if it isn't one); each match `{path, line, text, ranges}`, the text cut at 1000 characters and the ranges in UTF-16 code units; a directory's files before its directories, by name; files over 1 MiB, ones with a NUL in their first 8 KiB, and `.git`, `node_modules`, `target`, `.venv`, `__pycache__` and `.direnv` left out; at most 500 lines, 256 MiB read and 10 s, `truncated` past them; `ReadRequest.grep` to the host, answered as `FsGrep`), for a project's viewers and threads. Either snapshot may be the machine's workspace's or another workspace's in its lineage (the machine it was made from, or one made from it) in a project the caller can see; anything else is a 404. `apid` asks a worker host over `anastro/host/1` (`POST /v1/fs/diff`, `POST /v1/fs/read`, which the host agent passes to `dwfsd`): the machine's own while it runs, else the host it last ran on while that is ready, else the ready host heartbeating last. A host without a grant on a snapshot's workspace gets an RO one for 10 minutes (`catalog::grant_ro`, which never touches an RW grant), and `schedd` leaves unexpired RO grants alone. On the machine's host `dwfsd` reads with the machine's mounted volume, which has what it sealed before that is Portable; anywhere else it takes an RO lease on each snapshot (Portable only: a 409 until it is), unwraps the LMK with one through `keyd`, opens the lineage read-only without mounting it, and releases the leases after. The engine's `browse` reads a snapshot's tree by path and diffs two by path (`Volume::diff_paths`): the tree diff, with directories named by their parent links and files changed in place found with one scan of the new tree's directory entries; a name pointing at another file is `modified` (an editor's save by rename), one file under another name `renamed`, a deleted or new directory lists its entries, and time-only changes aren't listed. An answer has each change (`added`, `deleted`, `modified`, `renamed`; kind, whether the contents changed, sizes and modes before and after) and, with `patch` (the default), `diff`: unified diffs of text files up to 256 KiB (a file with no hunks, empty or changed only in whitespace that's ignored, has just its `---`/`+++` header) and a line for every other change, capped at 1 MiB (`truncated`; the changes past the cap are read one at a time with `path`). `ignore_whitespace` compares lines as `git diff -w` does (`similar`'s `IgnoreAll`). Diffs are cached per `(a, b)`, and whether whitespace was ignored, on the runner that computed them (`<state>/diffs/<lineage>/`, the 256 newest per lineage), sealed with a key from the LMK; one path's isn't cached. `GET /v1/machines?fs_id=` finds the machine whose workspace holds a snapshot, so `anastroctl machine diff <a> [<b>] [--name-status]`, `fs cat <fs_id> <path>` and `fs ls <fs_id> [<path>]` need no machine (or take `--machine`). The sidecar's `fs_diff` tool calls it (§14.3). `just kvm-e2e` runs them against real machines, running and stopped (§16.3). Not yet: the cache anywhere but on the runner that computed it, renames detected across a directory's deletion and re-creation, and a diff's directories collapsed for the UI.

What's built so far, of saving files from the web UI (§15.3): `PUT /v1/machines/{id}/files?path=` (`{content, expected_sha256?}`, the contents base64, at most 8 MiB; for a project's editors) writes the running machine's live workspace, not a snapshot. `apid` asks the machine's host agent (`PUT /v1/machines/{id}/files` on `anastro/host/1`), which asks the guest agent (`write_file`, §14.2) to replace the file in `/workspace`, so the write takes the path a command's does: the guest's page cache, `virtiofsd`, and dirty blocks in the FUSE mount's volume, sealed at the next checkpoint. (`dwfsd` writing the volume on the host instead would leave the guest's and the kernel's caches stale behind long attribute timeouts, §13.15.) With `expected_sha256`, the SHA-256 of what the edit began from, a file that holds anything else now (a command or terminal changed it) is refused and kept: a 409 of problem type `urn:anastro:problem:file-changed` (the host agent's 412). The save is then checkpointed, linking nothing, as a person's terminal session's changes are recorded (§14.5): the answer's `fs_id` is the new head, so the save is in the machine's history and diffs at once, and the next read of the head has it; a checkpoint that fails says why in `checkpoint_error`, and the save is in the next one. A machine that isn't running, or is going down, is a 409 (resume it first), as is one without a workspace; a guest agent from before `write_file` answers that it's too old (restart the machine). `just kvm-test` saves through a real guest, refuses a stale save, and finds the file on the host after a `sync`.

### 13.12 GC and accounting

Run by the `schedd` leader with no keys, on `[filesystem.gc] schedule`:

1. **Mark** live node and block IDs incrementally from the ref manifests of live snapshots (§13.11).
2. **Repack** sparse and small packs (§13.8).
3. **Tombstone** packs with no live entries last written more than `grace` (24 h) ago. The grace period protects packs uploaded for a snapshot whose CAS hasn't committed yet; every upload refreshes the object's timestamp; a tombstoned pack that becomes live again (a late commit or an adopted orphan) is un-tombstoned.
4. **Delete** packs superseded or tombstoned for at least `delete_after` (7 days, never shorter than the Postgres PITR window; §13.14).
5. **Usage:** refresh per workspace and org:
   - **referenced bytes**: logical size of blocks reachable from live snapshots;
   - **exclusive bytes**: bytes freed if the workspace were deleted;
   - **tombstoned bytes**: bytes waiting out `delete_after`.

GC uses the workspaces store's root credentials, never touches the backups store, and only deletes under `o/<org>/packs/` and `o/<org>/snap/`. Runners never delete.

**Deletion guarantee:** objects exclusive to a deleted workspace or released snapshot are removed within `grace` + `delete_after` + one sweep interval (about 8 days with defaults). The only cryptographic guarantee is org-level, by KEK revocation.

What's built so far: `dwfs_control::gc::run_once(&db, &store, &GcOptions)` is one pass over every org, for `schedd` to run on `[filesystem.gc] schedule` (`GcOptions::from_config`); an advisory lock keeps two from overlapping. It reads each ref manifest a live snapshot needs into the catalog once, so a pass fetches only new ones; marking is one depth-first walk over the snapshot forest that, at each live snapshot, marks only what was added since its nearest live ancestor in the same workspace. Tombstoning skips packs uploaded within `grace`, by the catalog's or the store's timestamp; every upload (`PresignPuts`, `RegisterLocations`) refreshes a pack and revives a tombstoned one. Deletion claims a pack (`deleting`), deletes the object, then drops the row and its locations, so neither a revival nor a re-upload can race it; `LookupLocations` offers only live packs, so a runner never dedups against one on its way out. Deletion waits while a live snapshot committed within `delete_after` has no ref manifest in the store yet. Snapshots nothing needs (neither live nor an ancestor of one) are deleted after `delete_after`, row first; one a thread link still references stays. Usage per workspace and per org goes to `dwfs.usage`: referenced and exclusive bytes count the located (ciphertext) length of live IDs; tombstoned bytes, superseded and tombstoned packs, are per org. Each pass's report is kept (`anastroctl cluster fs status`), with when it started. `anastroctl cluster fs gc --now` (`POST /v1/fs/gc`, `cluster:operator`) asks for a pass at once: the request waits in `dwfs.state.gc_requested_at` (migration 0015), the leader runs a pass while one does, and a pass that started after it clears it; the CLI waits for that pass and prints what it tombstoned and deleted, failing if it reported errors (`fs gc` alone shows the last pass that way). `just kvm-e2e` runs passes over a real S3 store (§16.3). Property tests run random histories (commits with dedup, pins, forks, retirements; GC with `grace` and `delete_after` at zero) and check that every pack a root reaches is still in the store, and random lease sequences (acquire, commit, renew, release, expiry, fencing) for the lease and CAS invariants (§16.3). The `schedd` leader runs a pass beside its scheduling passes when `[filesystem.gc] schedule` has fired since the last (`dwfs.state.last_gc_at`; at once if none ever ran) or a reindex is waiting (§13.14), and waits 5 minutes after one that fails; it uses the workspaces store with its root credentials (§12.3) and adds `anastro_db::threads::LINK_ROOTS` to the roots: the snapshot of each thread checkpoint link whose tool call (its task ID) is still in the thread's Pi session, or whose thread no session holds yet. The sidecar applies `rolled_back_retention` and removes unreachable checkpoint links and inline payload records (§14.7). No `pd/` blob objects are written today, so there is no separate payload bucket to collect. Not yet: the DWFS alerts.

### 13.13 Keys

**Hierarchy**

| Key | Scope | Released to | Used for |
| --- | --- | --- | --- |
| Org KEK | Org | Never released; held by the key provider | Wraps OCKs and LMKs |
| OCK (Org Chunk Key) | Org | **RW** lease holders | Computing block IDs and block keys for new writes (dedup) |
| LMK (Lineage Metadata Key) | Lineage | RW and RO lease holders | Encrypting and decrypting tree nodes and snapshot objects; block keys inside the tree allow data reads |

- **RO runners never receive the OCK.** They can read only blocks referenced by trees they can decrypt.
- **Accepted risk:** an RW runner holding the OCK could decrypt any org block it manages to fetch. Mitigations: lease-scoped object-store credentials (§12.3: org prefix only, read-only, expiring with the lease; writes only through per-pack presigned URLs), `dwfsd` running on the host rather than in microVM guests (§13.2), and, in a later iteration, attestation-gated key release (§21).

**Lease-bound release.** The key provider unwraps only for a caller presenting a valid lease token whose bound runner endpoint ID matches the authenticated iroh connection. Every unwrap is logged with lease and runner identity. `dwfsd` keeps unwrapped keys in memory and zeroizes them on lease release or expiry.

Revocation prevents another unwrap or renewal, but it cannot make a runner forget an LMK or plaintext it already received. Already-minted read-only object-store credentials also remain usable until their expiry; `apid` caps that expiry at the lease expiry, 60 seconds from issue with the default lease TTL. Revocation therefore bounds new object-store reads to the remaining lease lifetime, but does not retract cached ciphertext, an LMK or plaintext from a compromised runner.

**Key provider: `keyd`.** Each org gets its own KEK when the org is created, generated by `keyd` on the control-plane nodes. Org KEKs are wrapped by a **DWFS root key**, separate from the `secretd` KEK, sealed to each node's TPM, with recovery material in `secrets.age`. `keyd` enforces the lease-bound policy above and logs every unwrap. The trade-off: it shares hardware with the control plane, so a fully compromised control-plane node could release keys. External key providers (cloud KMS, OpenBao, attestation-gated release) are deferred (§21); the provider interface is kept so they can be added without format changes.

**Losing the DWFS root key loses every workspace.** Its recovery material is bootstrap-class: run `anastroctl cluster bundle update` after any rotation.

**Shredding.** Org shred revokes or deletes the KEK, making every OCK and LMK unrecoverable. `anastroctl cluster fs org shred <id>` destroys the org's wrapped KEK; copies in Postgres backups remain until those backups expire, so the shred completes after the backup retention period. Workspace deletion is a GC guarantee (§13.12), not a cryptographic one, because blocks are deduplicated org-wide.

What's built so far: **`anastrod keyd`**. The DWFS root key is the secret `dwfs/root_key`, so it is sealed on each node like every other (systemd-creds, to the TPM when there is one, §8.7) with its recovery copy in `secrets.age`. Org KEKs live in `keyd.org_keks` (migration 0009), each sealed with the root key (XChaCha20-Poly1305, bound to the org, tagged with an ID derived from the root key); `keyd` gives every org without one a KEK within 5 seconds of its creation, and on first use. OCKs and LMKs are 32 random bytes, wrapped with the org's KEK and bound to org, kind and lineage, as opaque base64 strings the catalog keeps; their plaintext leaves `keyd` only in an unwrap. The same 5-second sweep fills the catalog's key columns: every DWFS org without a `wrapped_ock` and every lineage without a `wrapped_lmk` (of an org whose KEK isn't shredded) gets one, stored as the sealed bytes. `apid` reaches `keyd` over a local socket (`/run/anastro-keyd/admin.sock`, mode 0660, group `anastro-keyd`; `anastro_keyd::client::Admin`): `POST /v1/orgs/{org}/keys` (`{kind, lineage?}`) for a new wrapped key, `DELETE /v1/orgs/{org}/kek` to shred (the row keeps the org's ID with no KEK, so it never gets another; deleting the org deletes the row). Runners call `POST /v1/unwrap` on `dwfs-key/1` (`{token, keys: [{kind, lineage?, wrapped}]}`), which `machined` forwards to `keyd` like `anastro/api/1` to `apid`, prefixed with the peer: the token must verify against `dwfs/lease_signing_key`'s public half and not have expired, its `runner` must be the connection's endpoint, an OCK needs an RW lease and an LMK must be the lease's lineage's. Each unwrap is a `key.unwrapped` event (subject `org:<id>`; lease, runner, workspace, lineage, mode, epoch, kinds) and a log line; one that can't be recorded isn't served. Lease tokens (`anastro_agent_proto::lease`) are `dwfs2.<claims>.<signature>`, base64url: JSON claims `{lease, org, workspace, lineage, branch?, snapshot?, mode, epoch, grant_generation, runner, exp}` and an Ed25519 signature over `anastro-dwfs-lease/2\n` and the claims, with `dwfs/lease_signing_key` (a 32-byte seed, hex) as the key; `LeaseSigner` signs (for `apid`), `LeaseVerifier` verifies (for `keyd` and runners' peers, §13.8). `keyd` runs as its own user with `mlockall` and `PR_SET_DUMPABLE` off (it refuses to start unlocked, but for `--allow-unlocked-memory` in development), no core dumps or swap, and no network but the database's (§16.1); `machined` starts it with the filesystem on and the built-in provider once the node holds both keys, passing them (and in HA the database password) as systemd credentials; without them it raises `KeyProviderUnavailable`. It logs into Postgres as `apid`'s role (an ident map in single mode). `just kvm-e2e` runs it on a converged node unsealed with both keys, unwrapping for the host's `dwfsd` through the host agent's endpoint (§16.3). Not yet: wrapping for an RO lease on a snapshot of an ancestor lineage (a token names one lineage), pausing `keyd`'s writes at a major upgrade's cutover as `apid`'s are (§6.5), wrapping for external key providers. `anastroctl cluster bundle rekey --dwfs-root` rotates the root with the previous root retained until every configured filesystem node has rewrapped its org KEKs. Retrying continues the bundle's existing rotation. `anastroctl cluster fs org shred <org UUID> --confirm 'shred <org UUID>'` requires the org's human owner and an exact confirmation; it destroys the KEK, revokes grants and leases and fences branches. Copies in database backups remain until backup expiry.

What's built so far: the hierarchy below the KEK: `K_id`, `K_enc` and block keys from the OCK, and the node, snapshot, chunk-boundary and file-handle keys from the LMK (all HKDF-SHA256); RO mounts get no OCK. `crypto::KeyProvider` (`unwrap` of a wrapped OCK or LMK, given the lease token, org and lineage) is the seam `keyd` plugs into: `UnwrapRequest::wire` is the key as `keyd`'s `POST /v1/unwrap` takes it (`{kind, lineage?, wrapped}`, `wrapped` base64, the lineage only for an LMK; `keyd` reads the org from the token), `crypto::unwrapped` reads a key from its answer, and `crypto::decode_wrapped` turns the catalog's base64 into what `UnwrapRequest` takes. There is one wrapped-key format, `keyd`'s, in `anastro_agent_proto::dwfs_key::wrap` (feature `keys`): `0x01 || nonce (24) || XChaCha20-Poly1305(KEK, key)`, with `anastro/keyd/{ock,lmk}/1\0`, the org and (for an LMK) the lineage as associated data; `keyd` wraps and unwraps with it, and the engine's `wrap_key`/`unwrap_key` (for `LocalKeyProvider`, in tests and tools holding a KEK) are the same code. A test has `keyd` generate an OCK and an LMK and checks that the engine's in-process provider, given the org's KEK, and the engine's `KeyProvider` requests sent to `keyd` over `dwfs-key/1` unwrap them to the same keys (an RO lease getting no OCK), and that `keyd` unwraps what the engine wraps. Unwrapped keys are zeroized when dropped.

### 13.14 Restores and GC safety

Restoring Postgres to time *T* rewinds the catalog, Pi Durable's log and the checkpoint links to *T* together, while the workspaces bucket keeps everything written since. Two rules keep that safe:

1. **No pack referenced at any restorable point is ever missing.** Packs are physically deleted only after being superseded or tombstoned for `delete_after`, and validation requires `backup.policy.pitr_window ≤ filesystem.gc.delete_after`.
2. **Nothing written after *T* is silently destroyed.** On restore, `apid` starts in `fs-restore` mode:
   - every branch epoch is bumped and every lease expired, so all runners are fenced;
   - runners' snapshots sealed after *T* fail their CAS and become **Orphaned**, recoverable for `orphan_retention` with `AdoptOrphan`;
   - GC is paused, because packs uploaded after *T* are unknown to the restored catalog and would look like garbage;
   - `anastroctl cluster fs reindex --since <T>` rebuilds `locations` and `packs` from the plaintext pack indexes in the bucket. GC resumes when reindexing finishes.

A Pi Durable log stored outside the restored database may still reference post-*T* snapshots; it reattaches them with `AdoptOrphan`, which verifies every referenced pack exists before re-running the head CAS.

What's built so far: a restore (`POST /v1/backups/restore`) calls `dwfs.begin_restore(T)` on the restored database before `apid` starts: every branch epoch is bumped, every lease expired, and GC holds for a reindex since *T* (the last day, for a restore to the end of the archive). The next GC pass runs it first (`restore::reindex`): each pack written to the store since then that the catalog lacks gets its row and locations from its index, and each snapshot object whose parent the catalog has is recorded as Orphaned (and uploaded), kept for `orphan_retention` and adoptable; the rest are reported as unattached. GC collects nothing until the reindex succeeds, and then the restore state clears. `anastroctl cluster fs reindex --since <T>` asks for one by hand. `AdoptOrphan` reads a snapshot the catalog lacks, and ancestors it also lacks, from the store. GC never deletes a pack the catalog doesn't know. Not yet: a restore of a Patroni cluster tested with DWFS.

### 13.15 Frontends

**macOS: NFSv3 loopback**

- `dwfsd` runs an NFSv3 and MOUNT server on `127.0.0.1` with an ephemeral port and mounts it with `/sbin/mount_nfs`.
- Starting options (validated by benchmarks, §16.4): `vers=3,tcp,port=<p>,mountport=<p>,locallocks,rdirplus,nobrowse,nodev,nosuid,noexec,actimeo=…`. `locallocks` keeps locks in the client kernel; `rdirplus` cuts `stat` round trips; `nobrowse` hides the mount from Finder. Attribute caches can be long because the engine is the only writer behind one client; any engine-side change (rollback, remount) remounts the volume. In a Tart guest, the guest agent pins the workspace before listening. Darwin has no `openat2`, so each traversed descriptor must retain the root's `st_dev`, NFS source, filesystem type, mountpoint and security flags. Path canonicalization is not an authority.
- **File handles** encode `{lineage_hash, ino, generation}`, stable across daemon restarts; stale handles return `NFS3ERR_STALE`.
- `.nfsXXXX` silly-rename files go to the local layer and are deleted with their last reference.
- **Hygiene at mount:** `mdutil -i off`, with platform junk kept in the local layer. Operators may set `DSDontWriteNetworkStores` themselves; mounting does not change global Finder settings.
- **FSEvents** must work for changes made through the mount; this is a release gate because Xcode and file watchers depend on it.
- Mount points: per machine inside a Tart VM (`/Users/<sandbox>/workspace`), or user-chosen on an operator's Mac (`~/Workspaces/<name>`), never under `/Volumes`.

**Linux: FUSE, exported into microVMs**

- libfuse3 through the `fuser` crate, with `writeback_cache`, `default_permissions` and `parallel_dirops` where available; long entry and attribute timeouts (single writer; rollbacks remount); passthrough for clean cached files.
- The flush barrier uses `syncfs()` on an fd opened on the mount root.
- **microVMs:** the FUSE mount lives on the host and is exported into the guest by one `virtiofsd` per machine, with `cache=auto` and DAX off, so guest dirty pages reach the host only through `syncfs()` (§13.7). The guest sees ordinary files; xattrs pass through as `user.*`. What's built so far, in the guest: its init mounts the share with the tag `workspace` at `/workspace` with `nodev,nosuid,noexec`. Before accepting requests, the guest agent opens that root once and records its mount ID, mountinfo root, mountpoint, filesystem type, source and flags. Reads, secret writes and removes, editor saves, and `syncfs()` start from close-on-exec duplicates of that descriptor; Linux parent walks use `openat2(BENEATH|NO_XDEV|NO_SYMLINKS)`. A replacement at `/workspace` is never re-attested per request. A detached, moved or insecurely remounted original fails closed. Live migration preserves the guest kernel mount and its descriptor while H1 verifies the target-side backing; a future guest-visible remount must quiesce requests, drain filesystem work, attest a new capability and atomically swap it before resuming. `just kvm-test` checks a file written in the guest is on the host after a `sync`, with `virtiofsd --cache=auto --xattr`, and that a command, in a mount namespace of its own and without `CAP_SYS_ADMIN` (its containment), can't bind over the workspace or into it, move it, remount it without its flags or unmount it, the workspace staying mounted as it was and the agent's writes landing in it; and that a symlink ancestor is refused. The agent's own checks (the recorded mount identity, the pinned root) stay as a second line for a process that somehow could.
- **What's built so far:** the host agent runs one `virtiofsd` per machine (`--cache=auto --xattr`, sandboxed in its own namespaces), sharing `<vm_dir>/workspaces/<machine id>` as virtio-fs tag `workspace`. For a machine whose `MachineSpec.workspace` is set, `dwfsd` mounts the branch there before `virtiofsd` starts (a plain directory otherwise), and the booted machine's record keeps the mount's session: if `dwfsd` loses the mount (a restart), the host agent restarts the machine on a new one. `POST /v1/machines/{id}/checkpoint` on `anastro/host/1` asks the guest to `sync` (30 s, or the checkpoint fails) and then `dwfsd` to checkpoint, with the request's link; a machine without a workspace or mount is a `409`. Stopping a machine (spin-down, a restart for a new spec, destroy) checkpoints and unmounts once the VM and its `virtiofsd` are down; destroying never deletes a workspace path that is still a mount point. After a restart the host agent unmounts, with a checkpoint, what `dwfsd` holds for machines that don't run. A changed `workspace` restarts the machine (a restore remounts). While `dwfsd` reports the mount paused or fenced (§13.7), the machine is paused, and resumed once the lease renews; stopping a paused machine resumes it first so its guest can power off. `just kvm-e2e` checks it on KVM: the FUSE mount on the host, `virtiofs` at `/workspace` in the guest, the files across spin-down, resume, restore and a fork, and the mount gone after destroy (§16.3). In a live move `virtiofsd`'s state moves as paths (its default, `--migration-mode=find-paths`), and the target's runs with `--migration-on-error=guest-error`. Not yet: `--migration-mode=file-handles`.
- **Live moves** (§13.7): `virtiofsd` runs with `--migration-mode=file-handles`, so its state (the guest's inodes and open files) moves as file handles, which the new host's `virtiofsd` opens on the same tree mounted at the same path. The FUSE mount exports handles of `{ino, generation}` (`name_to_handle_at` works on it, as the NFS handles above), which stay valid on any runner holding the tree. Unlinked-but-open files need more: they're ephemeral, in no snapshot and no journal, so a new runner has no inode for their handles until the handover carries them too. Cloud Hypervisor moves a vhost-user device's state since version 54 (vhost-user's device state transfer, which `virtiofsd` implements, as QEMU does). Until file handles: the state moves as paths, which the source's `virtiofsd` finds for each inode the guest holds and the target's opens again on the same tree mounted at the same path; a file unlinked but still open can't be found that way, and errs in the guest after the move (`--migration-on-error=guest-error`) rather than failing it.

**FSKit (future).** A third macOS frontend once FSKit supports byte-range locks, flock, xattrs and change notifications with competitive per-operation overhead. The engine API needs no changes.

What's built so far: the engine API the frontends sit on (`dwfs_engine::Volume`): lookup, getattr, setattr, readdir with name cursors, read, write, create (files, directories, FIFOs, sockets), symlink, readlink, link, unlink, rmdir, rename (`RENAME_NOREPLACE`; `RENAME_EXCHANGE` is `ENOTSUP`), xattrs, open and release, fsync, sync and statfs, by inode number, with errors that carry their errno, and file handles of `{lineage_hash, ino, generation}`.

What's built so far, the FUSE frontend (`crates/dwfs-frontends`, Linux): the kernel protocol through `fuser` (its pure-Rust mount: `mount(2)` as root, `fusermount3` otherwise; no libfuse), with `default_permissions`, `allow_other` (for `virtiofsd`), `nodev`, `nosuid` and `noatime`, request threads with a cloned `/dev/fuse` each, and an hour's entry and attribute timeout; it asks for the writeback cache (RW mounts), parallel directory operations, symlink caching and export support (`lookup` of `.` and `..`). Opens keep the page cache. Directory listings are read page by page from the engine into the open handle, so offsets stay valid while the directory changes. xattrs are the `user.` namespace only (others are `ENOTSUP`); `mknod` of devices is `EPERM`. With the writeback cache the kernel owns times and flushes them with `SETATTR`, even for an inode whose last link went while it was cached; the frontend remembers such inodes until the kernel forgets them and answers those, so a `syncfs()` after an unlink doesn't fail the checkpoint barrier. Its tests mount through a real kernel against a local store (in a container with `/dev/fuse`), write as tools do (large files, appends, renames, links, modes, xattrs, a shared mapping, a regenerable directory, 1,500 entries in a directory), checkpoint with `syncfs()` and a seal, and mount the snapshot again on a fresh runner, read-write and read-only; `dwfsd`'s do the same through the runner, from one host to another. `crates/dwfs-frontends/examples/kvm_check.rs` boots the guest image under Cloud Hypervisor with `virtiofsd` sharing a FUSE mount (in the KVM test image, with `/dev/fuse`): the guest reads what the host wrote, writes, copies, links and renames without fsyncing, and after its `sync`, `syncfs()` on the mount and a seal (about 500 ms for 3 MiB new in a debug build), a fresh runner's read-only mount of the snapshot has all of it. `anastroctl cluster fs mount <machine> <directory> [--snapshot <id>]` mounts a Portable snapshot read-only, until Ctrl-C: an authenticated device gets a short-lived RO grant and reauthorizes every 20 seconds. Linux uses FUSE; macOS uses a loopback NFSv3 server, reserved client ports, stable engine handles and `mount_nfs`. A node-local store cannot be mounted remotely; workstation mounts require S3/R2. The NFS adapter's operations, stale handles and authorization fences have contract tests; kernel macOS mounting and FSEvents remain unverified. `anastroctl cluster fs mount <machine> <directory> --write --confirm "take over <machine UUID>"` takes over its live branch. A project editor on an enrolled device reserves the branch, stops the machine, and waits for its old writer to release and its head to become Portable. The device renews a 90-second reservation with current project and device authorization; the catalog excludes other writers. The workstation uses the runner's journal, epoch fences, upload queue and local process lock. Ctrl-C unmounts before the final seal, waits for Portable, then releases the reservation. The machine stays stopped. A crash leaves recovery required even after the lease expires; rerun the mount on the same workstation to recover its journal before resuming the machine. An explicit restore to a retained snapshot can replace that interrupted branch after the reservation expires. Not yet: FUSE passthrough.

### 13.16 Future: per-platform layers

The reserved `platform:<key>` tag (for example `platform:darwin-arm64`, `platform:linux-x64`) will let regenerable dirs travel with snapshots:

- `.dwfs.toml` `[platform_layers] paths = ["node_modules/", ".venv/"]` moves those paths from `local` to `platform:<current>`.
- At mount, the engine shows the subtree for the current platform; if none exists, the directory appears empty and the `[[rebuild]]` hook runs.
- A snapshot carries several platform subtrees, and dedup works across them.

No format change is needed beyond using the reserved tag values.

---

## 14. Threads and machines

### 14.1 The model

A **thread** is a conversation. It lives on the control plane: Pi Durable runs the agent loop there, calls models, keeps the history, and handles steering and rollback. A thread has no compute of its own and **starts with no machines**.

A **machine** is a sandbox (a microVM, or a Seatbelt sandbox in a Mac VM) with its own workspace (§13). Machines are standalone resources in a project. A thread gets compute by creating machines, or attaching existing ones, through tools; people do the same from the UI, CLI, MCP or API.

```mermaid
flowchart LR
    subgraph CP["Control plane"]
      T1["Thread: Fix flaky auth test<br/>(Pi Durable)"]
      T2["Thread: Write release notes<br/>(no machines)"]
    end
    subgraph P["Project: api-server"]
      M1["Machine: auth-repro<br/>running on cp1"]
      M2["Machine: bench<br/>stopped"]
      M3["Machine: scratch<br/>created from CLI"]
    end
    T1 -- attached --> M1
    T1 -- attached --> M2
    M3 -. "not attached" .- P
```

| | Thread | Machine |
|---|---|---|
| Lives on | Control plane (Pi Durable sidecar, Postgres) | A worker host (or a converged node) while running; only its snapshots while stopped |
| Belongs to | A project; started by a user (its acting-as user, §18.6) | A project; has an owner (who created it, or the starting user of the thread that created it) |
| History | Pi Durable's log: messages, tool calls, steering, approvals, and the snapshot each committing tool call produced | Its own list of snapshots (§13.7) |
| Relationship | Has zero or more attached machines | Attached to **at most one** thread at a time, or to none |

### 14.2 Machine lifecycle

```mermaid
stateDiagram-v2
    [*] --> Running: create (from a snapshot or empty)
    Running --> Stopped: spin down (checkpoint, release compute)
    Stopped --> Running: resume (any suitable host, from its head snapshot)
    Running --> Destroyed: destroy (final checkpoint)
    Stopped --> Destroyed: destroy
    Destroyed --> [*]
```

- **Running** machines hold a host slot, an RW lease and a mount. A live move (§9.6) keeps a machine running: it changes host without passing through Stopped. **Stopped** machines hold nothing but their head snapshot, so they cost only storage. Resuming may land on a different host; prefetch hints (§13.7) keep the first commands fast.
- **Attach and detach** are independent of the state: a detached machine keeps running until it's spun down, and a stopped machine can be attached and resumed later.
- **Idle spin-down:** any running machine with no command, terminal or service activity for `[machines] idle_spin_down` (default 15 min) is checkpointed and stopped automatically, attached or not.
- **On a host** (what's built so far, `crates/hostagent`): running is a booted Cloud Hypervisor VM whose guest agent answers; stopped has no processes and keeps the machine's own disk (`/dev/vdb`) and workspace directory on the host; destroyed removes both. A machine with a workspace (`MachineSpec.workspace`) has it mounted by the host's `dwfsd` while it runs, and checkpointed and unmounted when it stops, so a stopped machine's files are its branch's head (§13.15); `just kvm-e2e` runs machines this way, with the node's own `dwfsd`, `keyd` and a `local` store (§16.3). Every heartbeat reports each machine's state, the generation it reached it for, its address, its last command, terminal or signal (`last_activity`), and why it failed. A machine that fails to start is retried with backoff from 5 s to 5 min, at once for a new generation. Changing CPUs, memory, disk size or environment restarts a running machine; `env` reaches each new command and terminal without one.
- **Nix environments** (`environment = { kind = "nix", flake = "github:you/envs#python" }`): the flake output is a guest image like the base one (a directory with `kernel`, `rootfs.img` and `cmdline`), which Anastro's flake makes with `lib.guestEnvironment { system, packages = pkgs: [ … ]; }`: the base image with more packages in its root. Hosts build nothing. The host agent accepts GitHub, GitLab, SourceHut, HTTPS archive and `git+https` references with public DNS names, then runs the image's `nix` (`services.anastro.nix`) against a store of its own on `vm_disk` (`<vm_dir>/nix`, a chroot store) with `max-jobs = 0`, so the closure comes from `[machines.nix] substituters`, signed by its `trusted_public_keys`: build environments in CI and push them to a cache. Evaluation runs as `anastro-nix-eval` in a transient systemd service with a minimal root, restricted Nix evaluation, no ambient proxy or registry, and no Unix sockets. Cgroup socket filters reject loopback, private, link-local, metadata, multicast and reserved destinations at connect time, including redirects and DNS answers that change after validation. The host agent tests the filter against its own loopback HTTP listener before each fetch, so a kernel or container manager without cgroup-BPF support fails closed. The unit also caps memory, CPU, processes, file size and elapsed time. Each flake reference keeps a GC root in `<vm_dir>/envs`; one fetched within the hour boots as it is, an older one is fetched again (a branch moves) and booted from the cache if that fails. A fetch that fails (not in a cache, no substituters, an evaluation error) is the machine's error, retried with the usual backoff. A flake reference into nixpkgs is refused when the machine is created, and a fetched output with no `kernel` fails as not a guest image: both say to leave the environment unset and install the package inside, where every machine has Nix; the agent's `machine.create` tool and system prompt say the same. A host lists the references it holds in its inventory's `environments`, which the scheduler prefers. Tests cover the reference policy, sandbox properties, proxy removal, bounded output and elapsed time, plus fetching and image validation through a stand-in `nix`; an environment from `lib.guestEnvironment` (with `hello`) passes `just kvm-test`'s checks under Cloud Hypervisor (`ANASTRO_GUEST_BASE` pointed at it). Not yet: collecting old environments from the host's store, and a host agent fetching one from a cache and booting it on KVM end to end.
- **Archived threads** detach all their machines and stop them. Machines a thread created are destroyed `[machines] destroy_after_archive` (default 7 days) after the thread is archived, unless someone kept or pinned them. Machines created outside a thread are never destroyed automatically.

What's built so far, inside the machine: the **base guest image** (`packages.<system>.guest-base`, from `nix/guest`), a directory of three files the host agent boots a microVM from. `kernel` is Linux with all that Cloud Hypervisor's VM needs built in (virtio over PCI for block, net, vsock, virtiofs, console, rng and balloon; erofs, ext4 and overlayfs; the clock from the RTC at boot, without which TLS refuses every certificate; no modules, no initrd): `Image` on aarch64, `vmlinux` for PVH boot on x86_64. `rootfs.img` is the read-only root (erofs, lz4hc) for the first disk (`/dev/vda`), with what an agent reaches for without asking: bash, coreutils, git and gh, curl and wget, CA certificates, Nix, python3 and uv, node and npm, gcc, make and pkg-config, ripgrep, fd, jq, sqlite3, zip and unzip, rsync, ssh, util-linux (`mount`, `lsblk`), tmux, vim and nano, and a few small tools; about 940 MiB on aarch64 (1.7 GiB unpacked, of which gcc is 270 MiB, nixpkgs' source 210 and Python 140). There's no pip outside a virtualenv: `pip` says to use uv (`uv venv` and `uv pip install`, or `uv run --with`), and `UV_PYTHON_PREFERENCE=only-managed` has uv fetch its own Python, whose prebuilt wheels then run. **nix-ld** runs binaries built for other Linux distributions: the FHS loader (`/lib/ld-linux-aarch64.so.1`, `/lib64/ld-linux-x86-64.so.2`) is nix-ld, which loads the real one (`NIX_LD`) with a few common libraries on the path (`NIX_LD_LIBRARY_PATH`: libstdc++, zlib, OpenSSL, curl and others), so a downloaded tool, uv's Python or an npm package's binary runs as it is. **Nix** in a machine is nixpkgs' stable `nix`, single-user as root (no daemon, `build-users-group` empty), so `nix shell nixpkgs#python3`, `nix run`, `nix profile install`, `nix develop` and flakes work in it, and `nix-shell -p` too (`nix-path = nixpkgs=flake:nixpkgs`). The flake registry is the image's own (`/etc/nix/registry.json`, the global one turned off with `flake-registry =`): `nixpkgs` is the nixpkgs the image was built from, its source in the image and locked by its NAR hash, so `nixpkgs#…` is neither fetched nor copied into the store again, and what it names is what the image's own paths are, so a package shares them and the cache has it. `/etc/nix/nix.conf` turns on `nix-command` and `flakes`, substitutes from `https://cache.nixos.org` with its key, builds in Nix's sandbox (the kernel has the user, mount, PID, network, IPC and UTS namespaces it needs) with `max-jobs = auto` and every core, and takes the image's CA bundle. The image's own store paths are registered in a database baked into it (`/nix/var/nix/db`, loaded from the closure's registration at build time), so Nix knows them as valid and never fetches them again, and the image's environment and CA bundle are GC roots, so `nix-collect-garbage` keeps them. Once Nix writes, its database is the disk's copy (in the overlay's upper layer), so on the first boot of another image on the same disk (an update, another environment) init registers the new image's paths from its registration (`/etc/nix/registration`) before the agent starts, then, without waiting, runs `nix-store --verify --repair`, which drops the old image's paths that are gone and fetches again those the disk's own paths still need (a profile's package that took the old image's glibc rather than fetching it), and keeps the registration beside the database (`/nix/var/nix/db/registration`) to know it's done; offline, it's tried again at the next boot. What Nix adds (`/nix/store`, `/nix/var`, its build directories under `/nix/var/nix/builds`, `~/.cache/nix`) is in the overlay's upper layer, so on the machine's own disk, not in memory, and it stays across restarts like any other change outside the workspace. Root's profiles (`~/.nix-profile/bin`, `/nix/var/nix/profiles/default/bin`) come before `/usr/bin` on `PATH`, in the agent's base environment (so every `exec`, a thread's bash calls included, and every terminal) and in `/etc/profile`; `NIX_SSL_CERT_FILE` is set beside `SSL_CERT_FILE`. A Nix environment's image (`lib.guestEnvironment`) has the same root with more in it, so the same Nix. On the KVM dev cluster (`just kvm-cluster`), a machine with 1 CPU and 1 GiB ran `nix run nixpkgs#hello` (the first time in 19 minutes, most of it fetching and unpacking nixpkgs under nested virtualization; again in a second), `nix shell nixpkgs#python3`, `nix profile install` and `nix develop`, kept its profile across a spin-down and resume and across new images, had the new image's paths registered and the old one's dropped, and fetched again its profile's package, deleted from the store, within ten seconds of booting a new image; `nix-collect-garbage` kept the image whole. `cmdline` is the kernel command line, to which the host agent adds the network (the kernel's `ip=`, which also brings up `lo`), `anastro.hostname=` and `anastro.dns=`. The node image carries it at `/etc/anastro/guest-base` (`services.anastro.guestBase`). Init is `anastro-guest` (`crates/guest`): as PID 1 it lays a writable overlay over the root, its upper layer on the machine's own disk (the second disk, `/dev/vdb`, made ext4 on its first boot; a tmpfs without one), so what changes outside the workspace stays on the host the machine's disk is on, and isn't in any snapshot; it mounts the workspace (§13.15), then runs itself again as the **guest agent** and restarts it if it exits. The agent serves the host agent on vsock port 1024, one request per connection (`agent_proto::guest`): `exec` runs `bash -lc` in `/workspace` (or a directory under it) as root, in a process group of its own, with a fixed base environment and the request's (§19.6), streaming its output and then its exit code or signal; a timeout kills the group, and output written after the command exits is read for 500 ms more. `signal` goes to that group, or, on a connection of its own, to every running command's (§14.6). `terminal` is a login shell on a PTY in a session of its own, resized by the in-band sequence; its output says, as the guest's own OSC 6973 (`ESC ] 6973 ; name BEL`, which terminals that don't know it ignore), the name of the program in the PTY's foreground when it changes (looked at every 500 ms, from the shell's `tpgid`), and no name once the shell is again. `sync` is `syncfs()` on the workspace and the root, for checkpoints (§13.7); `write_file` replaces a file under `/workspace` (§13.11) with a file beside it renamed over it, keeping its mode and writing through a symlink that stays in the workspace, unless it no longer holds the request's `expected_sha256` (`conflict`, with the SHA-256 of what it holds); `shutdown` powers off. Besides, the agent listens on the guest's loopback, `127.0.0.1:7446`, for the inference gateway (`OPENAI_BASE_URL` and `ANTHROPIC_BASE_URL` point there in a machine with a machine token), and carries each connection as it is to the host's vsock port 1026, where the host agent decides what passes (§17.4); without a host agent there a caller gets a 502. **`just kvm-test`** boots the image under Cloud Hypervisor in a container with `/dev/kvm` (on a Mac, Colima with nested virtualization; the image comes from the Nix builder as a Docker image, `legacyPackages.<system>.guest.kvmImage`), and checks all of it through Cloud Hypervisor's hybrid vsock socket, with the clock, `nix --version`, the base image's own paths valid in Nix's database (`nix-store --check-validity`) and a derivation built in the sandbox (its lane has no network, so nothing from a substituter), an agent's tools there (Python with ssl, sqlite3 and venv, node, a C program built and run, and built again for the FHS loader and run through nix-ld, `pip`'s hint, `nixpkgs#hello` evaluated offline), then that the root's changes, the built path among them, survive a reboot on the same disk, and that a path another image registered is dropped then. `crates/guest/src/testvm.rs` boots guests the same way for other tests (`just kvm-run`). `terminal` gets the request's environment (`MachineSpec.env`) like `exec`. A live move needs nothing of the guest (§9.6) but its sessions: each command and terminal is one, kept by an ID apart from the connection that started it (`crates/guest/src/session.rs`). The host agent names it (`apid` passes the bash run's ID), and an `exec` whose session the guest already has is refused, so a command never runs twice. A connection that ends leaves it running and its output kept; `attach_exec` and `attach_terminal` take it again from offsets (the bytes of each stream it printed), answered with where its output starts, and a new attachment takes it from the last. An exec keeps its last 4 MiB of output and a terminal its last 1 MiB: while a host is attached and that far behind, the command waits to write, as on a pipe; while none is, the oldest output goes, and a host attaching later is told how much (`lost`). A session without a host is kept 10 minutes, then a command or shell still running is killed; one that ended goes a minute after it ended or lost its host, whichever is later. `close` ends a session (a terminal hung up, a command killed); the host agent sends it when `apid` hangs up a terminal. A request without a session (an older host agent's, or a `[[rebuild]]` hook's) ends with its connection, as before, and `ping` says whether the agent keeps sessions, as one booted before it did doesn't. Tested outside a VM on Linux and macOS: a command and a terminal taken up again after their connection dropped, from exact offsets, the refusal to run twice, the hang-up without a session; the buffering is tested on any platform, and the host agent's and `apid`'s stand-in guests run the same sessions. Not yet: a user other than root, and booting the x86_64 image (its kernel config is written but only aarch64 has been booted).

Tart VM orchestration for dedicated Apple Silicon workers accepts macOS machines with `{ kind = "macos" }`. It advertises `macos` and its configured capabilities, such as `xcode`; Linux environments never land there. Each machine owns a Tart clone on the VM disk, an SSH tunnel with a pinned guest host key, a non-admin Seatbelt guest agent and a root-owned DWFS runner inside the VM. The workspace is `/Users/anastro/workspace`; no host directory is shared. The VM runner uses the macOS NFS frontend of §13.15 and reaches the control plane through a per-machine proxy restricted to its workspace, leases and keys. Checkpoints flush the whole VM, and stopping quiesces its sandbox, checkpoints and unmounts before stopping Tart. A crashed host agent adopts running VMs; a graceful host-agent exit checkpoints and stops them, since launchd uses the same signal for an unload and host shutdown. Stopped VMs resume on their existing clone. Mac machines move gracefully, and a host reboot checkpoints/stops them. The default resources are 4 CPUs, 8 GiB memory and a 64 GiB disk; the minimum is 4 CPUs, 4 GiB memory and 64 GiB disk, with at most two macOS VMs per host. `nix/macos/guest.nix` provisions a base image and `nix/macos/worker.nix` configures a nix-darwin worker. Its node key must be pinned in the cluster's signed config, and the base image needs root public-key SSH login and a non-admin `anastro` user. Runtime and transport contracts are tested with stand-ins. The VM runner selects loopback NFS and serves its private API and peer sockets. The host forwards authenticated peer requests to the right VM; transfer leases and provider reports remain scoped to its workspace. A state lock and persisted mount intents permit restart recovery without detaching unrelated exports. Put a local base image in the worker's `TART_HOME=/var/lib/anastro-vms/tart` before starting it. Tart boot, NFS/FSEvents and physical Mac operation remain hardware verification gates.

### 14.3 What a thread can do with machines

The agent works through these tools (all calls into the same machine API the CLI uses):

| Tool | What it does |
|---|---|
| `machine.create` | Create a machine in the thread's project (environment, capabilities, optional starting `fs_id`) and attach it to this thread |
| `machine.list` | Machines attached to this thread, and unattached machines in the project it may attach |
| `machine.attach` / `machine.detach` | Take over an unattached machine / let go of one (it keeps running until idle spin-down) |
| `machine.spin_down` | Checkpoint and stop an attached machine; it stays attached and resumes on next use |
| `machine.destroy` | Destroy an attached machine (approval required in supervised mode) |
| `machine.move` | Move an attached machine to another host or a Mac with a capability (§13.7) |
| `bash(machine, cmd)` | Run a command; committing calls return `{exit_code, output, fs_before, fs_after}` |
| `fs.checkpoint`, `fs.diff`, `fs.restore` | Snapshot, compare, or remount an earlier snapshot of an attached machine |
| `mcp__<server>__<tool>` | A tool of one of the org's connectors (remote MCP servers), called through `apid` as the thread's acting-as user (§19.9) |
| `user.ask` | Ask the person one to four questions, each with options, and wait for the answers (§14.6), in supervised and full access alike |
| `todo.update` | Keep a task list for the work, each step pending, in progress or completed (§14.11) |

The tools are named with `_` for `.` (`machine_create`, `machine_spin_down`, `fs_checkpoint`, `user_ask`, `todo_update`): model providers allow only `[a-zA-Z0-9_-]` in function names.

- The agent is told to spin down or detach machines when it's finished with them; idle spin-down is the backstop.
- A machine can be attached to only one thread, because it has a single writer (§13.7). Attaching a machine that another thread holds requires that thread to detach it first, or a project owner to force it.
- People can attach, detach, spin down and destroy machines from the UI or CLI too; those actions appear in the thread's log as entries, so the agent sees them.

What's built so far: the sidecar's tools (`agents/src/tools.ts`) call `/v1/machines` (`POST`, `GET ?project=`, `/{id}/attach`, `/detach`, `/spin-down`, `/move`, `/bash` with `{cmd, commit}`, `/checkpoint`, `GET /{id}/diff?from=&to=`, `/restore`, `DELETE /{id}`) with the thread's token, as the shapes in §15.5 describe; machines are named by ID or by name within the project. `bash`, `machine_destroy` and `fs_restore` ask for approval in supervised mode unless a project rule allows them (§14.6). The tools are typed against the cluster API's generated client, and tested against an in-memory fake of it; the machine API's own tests make the calls the tools make, with a thread token and the tools' headers, and `just kvm-e2e` runs `machine_create` and `bash` against the real API and real machines (§16.3). `machine_create` takes `name`, `environment`, `cpus`, `memory_mib` and `disk_gib`. The `bash` tool asks for the call's event stream (`Accept: text/event-stream`): each chunk of output becomes the call's running output as it comes (Pi's `api.output`), which the UI shows under the running call, its latest line and "Running · 4m 12s" from three seconds in, so a slow command (Nix unpacking nixpkgs) isn't mistaken for a stuck one; what the model reads is the whole output at the end, as before. A `bash` call that can't reach `apid` (a restart) is asked again with the same idempotency key, backing off for about a minute, so it gets the recorded result (whose output, replayed whole, adds only what wasn't shown yet); the sidecar's calls to `apid` have no idle timeout, since a bash call is quiet until its command ends. People's actions on a thread's machine are entries in its log (§14.5): attaching, detaching (and a project owner's `force` attach, in the thread it was taken from), spinning down, resuming, moving, destroying and restoring it, from the UI or CLI. Not yet: the system prompt's guidance beyond one paragraph.

### 14.4 Seeing what exists

- **Machines page** (UI) and `anastroctl machines list`: every machine in the org or project with its name, state, host, environment, attached thread (with a link), owner, created by (thread, user or service account), head snapshot, last activity, and running time.
- **Thread header:** a chip per attached machine showing its state and host, whose menu shows it in the panel, opens its terminal, spins it down (or resumes it) and detaches it. Detaching isn't confirmed: the machine keeps running and stays in the project, for this thread or another to attach again.
- **Filters:** attached / unattached, running / stopped, created by a thread / created directly, by owner.
- Every create, attach, detach, spin-down, resume, move and destroy is an event (§6.7) and an audit record (§18.7).

What's built so far:

- **The machine API** (§15.5): `POST /v1/machines`, `GET /v1/machines?project=&attached=&state=&thread=`, `GET`/`DELETE /v1/machines/{id}`, `POST /v1/machines/{id}/spin-down | resume | attach | detach | bash | signal | checkpoint | restore`, `GET /v1/machines/{id}/history` and `GET /v1/machines/{id}/terminal`. A machine resolves to its project through the shared resolver (`x-resource`, §18.5), and the caller's project role there decides: `viewer` reads, `editor` changes and runs, `owner` takes a machine from another thread with `force`; the org's owners and admins count as project owners. A caller with no role in the project gets 403, and one naming a machine that doesn't exist 404. Users, service accounts and threads create machines: a user or service account owns what it creates; a thread's machines are owned by its acting-as user, with the thread as creator. A machine is attached only to a thread of its own project. **Threads** (their tokens, §18.6) call the operations the tools need (all of them but `terminal`) as their acting-as user, in their own project only; they act only on machines attached to them, except to read and to attach an unattached one to themselves, and never `force`.
- **Lifecycle.** A new or resumed machine is `pending` until `schedd` places it (`starting`), and runs once its host reports it running for its current generation. Spin-down and destroy are desired states the host converges on at its next heartbeat, after a checkpoint of the machine's workspace (§13.11); a destroyed machine is gone once its host no longer reports it. A machine the host doesn't start within 10 minutes fails, and resuming it tries again. A stopped machine with a workspace resumes on any suitable host from its head snapshot, preferring the one it last ran on (its own disk is there), and waits for that host while it still holds the workspace's lease; one without a workspace (the filesystem was off) resumes only where its files are, waiting for room if it has to.
- **Idle spin-down**: `schedd` spins down running machines whose last activity (a bash call, a terminal, a signal, or what the host agent reports) is older than `[machines] idle_spin_down`, unless a bash call is under way.
- **bash**: `apid` finds the machine's host and proxies to its host agent's `anastro/host/1` (`POST /v1/machines/{id}/exec`, newline-delimited events). A stopped machine is resumed first. With `Accept: text/event-stream` the output streams as `output` events and a `result`; otherwise the call returns `{run, exit_code, signal, output, interrupted, error, replayed, fs_before, fs_after, checkpoint_error}`. With `commit` (the default), once the command ends `apid` asks the host to checkpoint the workspace (`POST /v1/machines/{id}/checkpoint` on `anastro/host/1`) and returns the head before and after it; a checkpoint that fails says why in `checkpoint_error`. The idempotency key is the body's `idempotency_key` or the `Idempotency-Key` header, as the sidecar sends it, and a retry gets the record, snapshots included. A caller that goes away before the command ends (an interrupt-mode steer aborts the request, §14.6; a dropped stream does too) interrupts it: SIGINT, then SIGKILL after `[pidurable] steer_grace` (5 s), and what it left is checkpointed and recorded with `interrupted: true`.
- **Terminals**: `GET /v1/machines/{id}/terminal` upgrades to a WebSocket bridged to the host agent's terminal (`Upgrade: anastro-terminal` on `anastro/host/1`).
- **Events** for every change: `machine.created`, `.scheduled`, `.unschedulable`, `.starting`/`.running`/`.stopping`/`.stopped`/`.failed` (as hosts report them), `.spin_down`, `.resume`, `.destroy`, `.destroyed`, `.attached`, `.detached`, `.host_lost`, `.bash`; `host.registered`, `.cordoned`, `.uncordoned`, `.unreachable`, `.lost`, `.recovered`. Authenticated mutating calls are audited by the gate (§18.7).
- **`anastroctl machine create [--from <fs_id>] | list | get | spin-down | resume | destroy | attach | detach | signal | checkpoint | history | restore`** (also `machines`), taking a machine's ID or its name; `anastroctl machine exec <machine> "<cmd>"` streams the output and exits with the command's code; `anastroctl cluster host list | cordon | uncordon | drain | rebalance`. `--project` takes the project's ID.
- **`schedd`** runs on every control-plane node, rendered and started by `machined`; the one holding `pg_try_advisory_lock` on a connection of its own leads. It isn't paused and repointed at a Postgres cutover as `apid` is (§6.2): its writes fail while the database is read-only, and the next pass catches up.
- **Tests** drive `apid`, `schedd`'s passes and fake host agents (`crates/fakehost`) in one process against real Postgres: placement, taints, cordons, capacity, failures, idle spin-down, bash routing and replays, terminals, host loss. A fake host with a fake `dwfsd` (`FakeHost::with_dwfs`) leases, commits and links in the real catalog, so the tests follow workspaces through placement, checkpoints, restores, forks, spin-down and resume elsewhere, a lost host's fencing, interrupts, and thread tokens' calls.

Project owners set environment and capability defaults at `GET`/`PUT /v1/projects/{project}/machine-defaults`, `anastroctl project machine-defaults`, or the Machines page. Creates inherit omitted fields; an explicit environment or capability list, including `[]`, overrides them. Archiving detaches and stops attached machines in the archive transaction. `schedd` destroys machines whose creator is an archived thread after `[machines] destroy_after_archive`; kept machines (`PUT /v1/machines/{id}/retention`, `anastroctl machine keep`, or Keep after archive), pinned snapshots, a new attachment and an unarchived creator protect them. Directly created machines never expire this way. Not yet: idempotent creates for a retried `machine_create`, and a terminal in `anastroctl`. An interrupt signals every command running in the machine, not only the call's (`anastro/host/1` signals machines, not runs).

### 14.5 How the filesystem is recorded in a thread

A committing tool call on an attached machine runs this inside `apid`:

1. Run the command (or skip it, for a bare checkpoint).
2. Checkpoint the machine: guest `syncfs()`, flush barrier, seal → `snapshot_id` (§13.7).
3. **One Postgres transaction:** DWFS head CAS on the machine's branch, and a **checkpoint link** `(thread, entry, machine) → snapshot_id`.
4. Return `{exit_code, output, fs_before, fs_after}` as the tool result, which Pi appends to the thread's log.

So the thread's log records, for every step, the snapshot of every machine it changed. A machine's current files are its head snapshot; a thread's view of a machine at any past entry is the latest link for that machine at or before that entry. If step 3 fails (a fenced lease), the tool result says so and the sealed snapshot becomes Orphaned, never silently attached.

Changes made outside the thread (a person's terminal session, a CLI command) are captured at the machine's next checkpoint and recorded as an entry in the thread's log, so the agent and rollbacks see them. A file a person saves in the Files tab is written to the running machine and checkpointed at once (§13.11), so it's the machine's head before the agent's next call begins; a save made from an older read of the file than what the machine holds is refused rather than overwriting the agent's change.

What's built so far: every tool call sends `Idempotency-Key: <thread>/<task>` and `X-Anastro-Thread-Entry: <conversation>/<task>`, where `<task>` is the Pi ID of the call's tool task: Pi mints entry and task IDs from one ordered space per session, so the task's ID is the call's place in the log. `anastro_db::threads::link_checkpoint` writes a link, idempotently, in a caller's transaction, and `machines_at` answers "each of thread *t*'s machines' snapshot as of entry *e* of conversation *c*": the latest of *t*'s links at or before *e* along *c*'s fork chain (read from Pi's conversation records). A forked thread works on copies of its parent's machines, so it gets the parent's links up to the fork point for its copies (§14.7) rather than seeing the parent's own. The machine API reads those headers: a committing bash call or a bare checkpoint from a thread token sends its link, `{thread, entry: "<conversation>/<task>", machine}`, with the checkpoint request to the host (`CheckpointRequest.link`), whose `dwfsd` passes it to `CommitSnapshot`, so the link is written in the head CAS's transaction; other callers' checkpoints link nothing. A checkpoint that found nothing changed commits the head it already has again, with its link, on a branch restored or forked from another's snapshot too (where `dwfsd`, sealing the same tree, sends no parent). `just kvm-e2e` checks the links a thread's committing calls write, against the `fs_after` its log shows (§16.3).

Changes made outside the thread are entries too (`crates/api/src/cluster/activity.rs`): a file saved from the Files tab, a person's committing `bash` (`anastroctl machine exec`) that changed the files, a terminal session's changes, a restore, and the lifecycle actions of §14.3. Each is two Pi writes by the sidecar's `POST /threads/{id}/activity`. The `anastro.activity` entry is what the log shows: its `data` has `action`, `by`, `machine`, `text`, `at`, and `path`, `command`, `exit_code`, `fs_before`, `fs_after` as they apply; a write of data alone changes nothing the model sees, so Pi places it at once, even mid-run, at the moment of the change. The `anastro.activity-told` entry carries `text` inside `<activity>` as a user message, which the system prompt says isn't a request: an idle thread's agent reads it at its next turn, and a working one's at its next turn boundary, as a steer; the log doesn't show it. Nothing runs because of either. Only people and service accounts make them; a thread's own calls are its tool calls. A change to the files is linked at the activity entry (`threads::link_activity`; behind a queued reset, at its submission, whose ID Pi minted at the change). The link is written only while the change is still the machine's head and no committing command is running in it; otherwise a tool call's own link, ordered after, covers it. Links at activity entries and submissions are retention roots as tool calls' are (`LINK_ROOTS`). A terminal session is checkpointed while it's open, not only when it ends: once it has had input and then goes quiet (no input or output) for `terminal_quiet` (30 s), at least every ten of those while it stays busy, and as it closes; each checkpoint that found changes is an entry, so a long session's changes reach the agent and rollbacks as they happen. An action is queued in `threads.activity_outbox` before the sidecar is asked, and delivered at once unless an older action of its thread waits; one the sidecar can't take stays queued, and every `apid` looks for due ones every 5 s, backing off from 2 s to 5 min, taking a thread's actions in order and none past one that waits, for up to a day. The sidecar admits a request ID once, so a delivery whose answer was lost makes no second entry; a thread that's gone or archived drops its actions. A change delivered late links only if it's still the head, as above. The web UI shows each as a line of its own in the timeline (who did what to which machine, and a failed command's exit code), kept out of a finished turn's "Worked for…" fold, since it isn't the agent's work.

### 14.6 Steering

`POST /v1/threads/{id}/steer` with `{message, mode}`:

| Mode | Behavior |
|---|---|
| `next_round` (default) | Pi Durable's steer: the message joins the running work after the current tool round. |
| `interrupt` | A running `bash` gets SIGINT, then SIGKILL after `steer_grace`. The step is recorded as interrupted **with a checkpoint of whatever the command left on disk**, so the log still matches the machine. Then the message is delivered. |
| `queue` | Runs after the current work finishes. |

What's built so far: the guest's half of `interrupt`. Each `bash` call is a process group in the guest, and a signal from the host agent goes to the whole group, so SIGINT reaches the command and what it started, and SIGKILL leaves nothing of it running but processes that left the group (`setsid`). `just kvm-test` checks that SIGINT ends a command and that SIGKILL ends one that ignores SIGINT.

Steering messages are entries in the log, so forks and replays see them. Approvals in supervised mode use the same path: the thread pauses on an approval entry and resumes when `POST /v1/threads/{id}/approvals/{approval_id}` records a decision. Steering a run that waits on approval redirects it (as in T3 Code): the pending approvals are declined, with the message as the reason, and the run goes on with the message. So do the agent's questions, in either mode: `user.ask` pauses on a question entry and resumes when `POST /v1/threads/{id}/questions/{question_id}` records the answers, or a dismissal, which the agent reads as `dismissed` and goes on without.

What's built so far: `POST /v1/threads/{id}/steer` (`next_round` by default) and `/messages` (`queue`) submit a Pi input: `next_round` is Pi's steer (`whenBusy: "steer"`), `queue` a follow-up. A `next_round` or `interrupt` steer is admitted first, then denies every pending approval in its sender's name (`apid` sends `sent_by`, `user:<id>`), with the message as the decision's `reason` (on the `anastro.approval-decision` entry too); the denied call's result says `They sent this instead: …`, and its round ends, so the steer joins the next model call. A queued message still waits for the decision, and so does a queued one steered with (`/queue/{qid}/steer`). `interrupt` steers and also aborts the tool calls running now; aborting a `bash` call aborts its request to the machine API, which is where SIGINT, `steer_grace` and the checkpoint of what the command left belong. A message (and a new thread's first one) may carry `attachments`, each `{name, media_type, data}` with `data` base64: `apid` takes at most 10, an image (`image/png`, `jpeg`, `gif`, `webp`, which must start as its type does) up to 5 MiB, a text file (`text/*`, JSON, XML, YAML, TOML, scripts, valid UTF-8) up to 512 KiB, 20 MiB in all, refusing more with 413 and the rest with 422; the thread API takes bodies up to 32 MiB, and so does the gate's read of a body for its `x-resource`. The sidecar makes them the user message's content: a list whose first part is the message's text (empty when there is none, which pi-ai leaves out of the request), then a text part per text file, its name on the first line and its text in a fence longer than any run of backticks in it, then `{type: "image", data, mimeType}` per image. The `pi.user` entry keeps that content (`model[0].content`), so the log shows them. A message or steer with `model` switches the thread's model before it's admitted: the conversation is configured for it (its next model call asks for it, the work under way's too), and `pi.threads.model` and `threads.threads.model` follow; a rollback keeps the thread's model on the new branch. Whether the gateway serves the model is its to say: a model it refuses fails the run. A new thread, a message or a steer may also carry `effort` (Pi's thinking levels: `off`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max`) and `fast` (the model's fast mode), which switch the thread the same way and stay until changed: the effort is the conversation's thinking level, which Pi sends in the model's dialect (`reasoning_effort` on Chat Completions, `reasoning.effort` on Responses, `off` as `none`; on Messages the hook adds it as `reasoning_effort`), and only once a thread has asked for one, so one that never chose an effort sends none and the model thinks as it does by default; fast mode adds `service_tier: "priority"` to each request, `speed: "fast"` on Messages (an `anastro-fast` extension's `beforeProviderRequest` hook); the gateway puts both the way the model's provider takes them (§17.3). `pi.threads` keeps `effort`, `fast` and the model's `context_window` (migration 0024), which `apid` sends with a model it knows (from the gateway's model table) and Pi compacts by, 200,000 otherwise; `threads.threads` has no copy, and `Thread.effort` and `Thread.fast` read the sidecar's. A rollback or a fork keeps them. `POST /v1/threads/{id}/compact` (`{instructions?}`, editor) compacts the thread's context: Pi summarizes the older entries while the thread goes on and places the summary (a `pi.compaction` entry) at once when idle, else at the next turn boundary; while it runs, `live.compactions` lists it. A message with `compact: true` (`/messages` only) waits for one first: the sidecar compacts, waits for the summary to be placed (or for there to be nothing to summarize, or for it to fail), then admits the message, so the call returns once the summary is in. Pi's automatic compaction (16,384 tokens below the window, starting in the background 32,768 before that) is as it was. A follow-up that waits for the current work is in Pi's inbox (the `pi.inbox` document), which any sidecar reads from Postgres; before admitting one the sidecar notes its attachments' names and the time under its request ID (`pi.queued`, migration 0022; it makes one up when the caller sent none), a note swept once the message has left the queue. `GET /v1/threads/{id}` lists them in `queued` (`{id, message, attachments: [{name, media_type}], created_at}`, oldest first, `id` the Pi submission), the event stream sends `queue` (`{conversation_id, queued}`) whenever the list changes, `DELETE /v1/threads/{id}/queue/{qid}` withdraws one (Pi's `abortSubmission`; 409 once it has started) and `POST /v1/threads/{id}/queue/{qid}/steer` withdraws it and steers with its content instead (`next_round`). `PATCH /v1/threads/{id}/queue/{qid}` (`{message?, attachments?, keep_attachments?, position?}`) edits one in place: its text, which of its `attachments` it keeps (by index; all by default) and new ones (checked as a message's are, at most 10 in all), and its place in the queue (0 is next, past the end last). The sidecar does it in one Pi commit on the inbox document, rewriting the item's content (its files still before its images) and moving the item among the follow-ups, whose order is the order they run in, and updates the `pi.queued` note; an item no longer in the inbox has started, a 409, and one never queued is a 404. Steers that wait for the next tool round aren't listed. A gated tool call records a pending approval in the conversation's `anastro.approvals` document and an `anastro.approval` entry, then waits on the document; `POST /v1/threads/{id}/approvals/{aid}` (`{decision: approve | deny, remember?}`, a person with `editor`, never a thread) writes the decision there and an `anastro.approval-decision` entry, and the call goes on or returns the denial to the model. `remember` (project `owner`) adds a `threads.allow_rules` row for the command; rules are exact commands or prefixes ending in `*`. A thread is `waiting` while an approval of a running call is pending; an approval whose call a restart interrupted no longer counts. `PATCH /v1/threads/{id}` with `access` switches a thread between `supervised` and `full`: the sidecar holding its session (`POST /threads/{id}/access`) changes the mode its tools read, so the next tool call goes by it, and `pi.threads.access` and `threads.threads.access` follow; a call already waiting on an approval still waits for its decision. The machine side of `interrupt` is built (§14.4: SIGINT, SIGKILL after `steer_grace`, a checkpoint, `interrupted: true`). `just kvm-e2e` steers a thread on a real machine with `next_round` and `interrupt` (§16.3). `user_ask` (`{questions: [{header, question, options: [{label, description?}], multi_select?}]}`: one to four questions, two to four options each, the header at most 30 characters) records its questions in the conversation's `anastro.questions` document and an `anastro.question` entry, then waits on the document, as an approval does; the person can always write their own answer instead of, or for `multi_select` besides, the options. `POST /v1/threads/{id}/questions/{qid}` (`{answers}`, per question in order the labels picked and the person's own answer, at least one each and one for a question that isn't `multi_select`; or `{dismiss: true}`; a person with `editor`, never a thread) writes them there with an `anastro.question-answer` entry carrying the whole question, and the call returns them to the model (`<header>: <question>` then `Answer: <a>, <b>` per question, or `dismissed: … Go on with your best judgment.`); a question is answered once, and after that it's a 409, as one no longer pending is; a bad answer is a 400. A thread is `waiting` while a question of a running call is pending, and `GET /v1/threads/{id}` lists it in `pending_questions` (`{id, questions, status, answers?, requested_at, answered_by?}`); the status event carries them too. The call is `replay: "safe"`: after a restart it runs again, finds the same question (Pi's `memo`) and waits on, so an answer given meanwhile counts, within Pi's `restartLimit` (five restarts in a row while it waits end it with an error result). A fork doesn't carry pending questions. Not yet: allow rules for built-in tools other than `bash` (MCP tools have them, §19.9).

### 14.7 Rollback and fork

`POST /v1/threads/{id}/rollback` with `{to_entry}` rewinds the conversation **and** every machine it used:

1. Pause the thread at the next step boundary (or interrupt).
2. Checkpoint every attached machine first, so the rollback itself can be undone.
3. Roll Pi Durable's log back to `to_entry`. Later entries stay as a side branch for `rolled_back_retention`.
4. Restore each machine's attachment and files as of `to_entry`:

| Machine at `to_entry` | Now | Result |
|---|---|---|
| Attached, had changes linked | Still attached | Remounted on a new branch from its linked snapshot (DWFS time travel, new epoch); services restart, `[[rebuild]]` hooks run if lockfiles changed |
| Attached | Detached, unattached elsewhere | Re-attached and restored as above |
| Attached | Attached to another thread, or destroyed | A new machine is created from the linked snapshot and attached; the other thread's machine is untouched |
| Already destroyed | Destroyed | Stays destroyed; its final checkpoint does not make it eligible for restoration |
| Not yet created | Exists, created after `to_entry` | Detached and stopped (not destroyed), so rolling forward can bring it back |

5. Resume the thread from `to_entry`.

`machines_at` excludes deletions at or before the selected entry on its conversation's fork chain. Agent deletions are recorded with the lifecycle change, even when the final checkpoint fails or the machine is stopped. People's deletions are linked through the activity outbox. Migration 0041 recovers earlier deletions from successful destroy results with checkpoint links and from people's activity entries.

- **Fork** (`POST /v1/threads/{id}/fork` with `{at_entry}`) creates a new thread from the log up to `at_entry`. The machines that were attached at that point are recreated as new, **stopped** machines from their linked snapshots and attached to the new thread; they start only when the new thread uses them. The original thread and its machines are untouched.
- **Undo a rollback:** the abandoned entries and the checkpoints from step 2 form a side branch; rolling forward to one of them is just another rollback.
- **External side effects can't be undone.** Steps that pushed to git, opened a PR, saved a secret or called external services are flagged `side_effect: external`; rolling back past one shows what remains in the world and asks for confirmation.

What's built so far: a thread and the threads forked from it are conversations of one Pi session. **Rollback** (`POST /v1/threads/{id}/rollback`, `{to_entry, branch?}`) aborts the thread's current work, forks its conversation at `to_entry` (Pi's fork: the new conversation sees the entries up to it and goes on independently) and makes the fork the thread's current branch; the conversation it left is listed in `pi.branches` with the entry it was left at, and `GET /v1/threads/{id}/entries?branch=` pages it. Rolling forward is a rollback with `branch` naming a side branch: it forks that branch at the entry. **Fork** (`POST /v1/threads/{id}/fork`, `{at_entry, title?}`) creates a new thread acting as the caller, whose conversation is a fork of this one's at the entry, in the same session. Both answer with each machine's snapshot as of the entry (`machines_at`, §14.5) and what was done with it (`action`, and `current`: the machine with those files now). The machine steps are `apid`'s, once the sidecar has rolled the log back: machines attached with nothing linked at `to_entry` are checkpointed, spun down and detached (`stopped`); each linked one still attached is remounted on a new branch from its snapshot (`restored`; `unchanged` if that is its head), one detached since and free is attached again and remounted (`reattached`), and one attached to another thread or destroyed is replaced by a new machine from the snapshot, running and attached (`recreated`); a running machine is checkpointed before it's remounted, so the rollback can be undone. A fork gets a new, stopped copy of each machine linked at `at_entry` (`copied`), with the original's resources, environment, env and tolerations and a workspace forked from the snapshot, owned by the caller and made by the new thread, and copies of the original's links up to the entry for its copy (`threads::copy_links`), so the fork's own rollbacks and forks reach its machines; a copy starts when the new thread uses it. A machine that can't be brought back is `failed`, with the reason, and the rest go on. `anastroctl thread rollback <thread> <entry> [--branch]` and `thread fork <thread> <entry>` print each machine's outcome. A fork's `at_entry` may be left out: the sidecar then forks at the thread's **latest stable point**, the newest of its 200 newest entries before which every tool call has its result (`stablePoint` in `agents/src/host.ts`), so a thread can be forked while it works without the fork inheriting a call nobody will answer; the fork says which entry it took (`forked_at_entry`). A fork may be a side chat (`side_chat`, §14.14) and may start on a `message`. A machine restored to a snapshot remounts it on a new branch and boots again, which runs its `[[rebuild]]` hooks and restarts its `[[service]]`s (§13.5, §13.11). The sidecar applies `[pidurable] rolled_back_retention` (30 days by default) under its session lease, including idle sessions. Expired branch selectors and unreachable checkpoint links are removed; surviving forks retain their inherited ancestors and owned conversations. Unreachable Pi records and document revisions, and completed forwarding commands older than one day, are collected. Payloads currently live inline in Postgres, so there is no separate payload bucket to collect. Not yet: the `side_effect: external` confirmation; pausing at a step boundary rather than aborting; and a recreated machine standing in for the one it replaced in later rollbacks (its links still name the original, so rolling back again before that point makes another).

### 14.8 Machines without a thread

Machines created from the CLI, MCP or API are plain machines: no conversation is involved.

```
anastroctl machine create --project api --nix github:acme/envs#node [--from <fs_id>] [--name scratch]
anastroctl machine exec <machine> "pnpm test"            # committing by default; prints output and fs_after
anastroctl machine history <machine>             # its snapshots, newest first
anastroctl machine restore <machine> <fs_id>     # remount an earlier snapshot (new branch)
anastroctl machine spin-down | resume | destroy | move <machine>
anastroctl machine attach <machine> --thread <id>   # hand it to a thread
```

Their history is their own snapshot list, kept by `[machines.history]` (default: the last 50 snapshots and everything from the last 30 days), plus pins.

What's built so far: all of the above but `--nix` (§14.2), on `POST /v1/machines/{id}/checkpoint`, `GET /v1/machines/{id}/history` (each snapshot's `fs_id`, parent, branch, state and commit time, and which is the head), `POST /v1/machines/{id}/restore` (`{fs_id}`, a snapshot of the machine's own workspace) and `POST /v1/machines/{id}/move` (`machine move <machine> [host]`), as §13.11 describes. `anastroctl machine exec` commits unless told `--no-commit` and prints `fs_after`. `Fs.Diff` is `GET /v1/machines/{id}/diff` and `anastroctl machine diff` (§13.11).

### 14.9 Running Pi Durable from Rust

Pi Durable is TypeScript, so it runs as a **sidecar** next to `anastrod` rather than inside it:

```mermaid
flowchart LR
    UI["Web UI"] -->|"OpenAPI: threads, steer, rollback"| API["anastrod apid (Rust)"]
    CLI["anastroctl / MCP"] -->|OpenAPI| API
    API -->|"internal OpenAPI: submit, steer, rollback, fork, events"| PD["anastro-agents<br/>Pi Durable sidecar (TypeScript, Node)"]
    PD -->|"tools: machine.*, bash, fs.* via generated TS client"| API
    PD -->|"Postgres storage adapter (schema pi)"| PG[("Postgres")]
    API -->|"threads, machines, dwfs schemas"| PG
    PD -->|"model calls with thread token"| GWY["apid inference gateway (§17)"]
```

- **`anastro-agents`** is a small TypeScript package in the repository. It hosts Pi Durable (`@earendil-works/pi-durable`, with `pi-ai` for model calls), implements a **Postgres storage adapter** for Pi's tables (schema `pi`), and exposes an internal API described by its own OpenAPI document (`api/openapi/agents.json`): submit, steer, rollback, fork, abort, retry, and an SSE event stream.
- **Rust calls it through a generated client.** `anastrod` never embeds a JavaScript runtime.
- **Machine tools call `anastrod`** through the generated TypeScript client. Every call carries Pi's `(thread, entry)` as its idempotency key, so a retried call after a crash never runs a command twice.
- Tool replay follows Pi Durable's model: `fs.checkpoint`, `fs.diff`, `machine.list`, `user.ask` and `todo.update` are `replay: "safe"`; `bash` and anything with external side effects are not replayed, and the model receives an interrupted result instead.
- Nix bundles the sidecar into one file, run by the image's Node; `machined` runs it as the `anastro-agents` unit on every control-plane (and converged) node. The sidecar runs in its own slice with CPU and memory limits, so busy threads can't starve Postgres. Threads are claimed through Postgres leases, so any node can resume any thread, and an `agents` role on worker hosts can be added later without other changes.

What's built so far: the sidecar (`agents/`, Node) runs Pi Durable 1.5.0. Its storage is `PostgresStorage` (`agents/src/storage.ts`), a port of Pi Durable's SQLite storage onto the `pi` tables with every row keyed by session; it passes Pi Durable's storage conformance suite. Each Pi session has one Harness, opened by the sidecar that holds the session's lease (`pi.leases`: holder, epoch, expiry, a 20 s TTL renewed every 5 s). Every storage commit re-reads the lease, `FOR SHARE`, in its own transaction and fails unless it's still the holder's at that epoch, so a sidecar that stalls past its lease can't write once another has taken the session. A request for a thread whose session another sidecar holds is queued in `pi.commands` with `pg_notify` as the doorbell; the holder runs it and writes the result back, so `apid` only ever calls the sidecar on its own node. Event streams for a session held elsewhere follow what the holder stores. Model calls go to the node's inference gateway through a pi-ai provider per thread whose key is the thread's token, on the dialect the model's account takes as it is (§17.3): `POST {apid}/v1/inference/responses` (pi-ai's `openai-responses`: `store: false`, the system prompt as a `developer` message, encrypted reasoning items replayed every turn) for `codex-oauth`, and for `openai-api-key` without a base URL; `POST {apid}/v1/inference/anthropic/v1/messages` (`anthropic-messages`, the token as `x-api-key`) for `anthropic-api-key`; and `POST {apid}/v1/inference/chat/completions` (`openai-completions`) for `openai-api-key` with a base URL, and whenever `apid` doesn't say. Each request names its account in `anastro-account`. `apid` finds both when it creates a thread, sends it a message or retries its run (`/retry` sends them too, and the sidecar configures the thread with them before Pi continues), and sends them as `dialect` and `account` with `model` and `context_window` (`pi.threads` keeps them, migration 0026): of the project's org's accounts, default first, then oldest, the only one, else the first whose models (as `GET /v1/inference/models` lists them) include the thread's. A thread without a model gets the first account that lists any, and its first model, recorded as the thread's: a new thread works with whatever account the org has, and one from before there was any gets it with its next message or Retry, as does one whose run failed on a dialect its account doesn't take. The internal API (`api/openapi/agents.json`, Hono with zod schemas) has `POST /threads`, `GET /threads/{id}`, `/submit`, `/retry`, `/abort`, `/archive`, `/approvals/{approval}`, `/questions/{question}`, `/rollback`, `/fork`, `/access`, `/compact`, `DELETE /threads/{id}` (§14.12), `DELETE` and `PATCH /threads/{id}/queue/{queued}`, `POST /threads/{id}/queue/{queued}/steer`, `GET /threads/{id}/entries` and an SSE `GET /threads/{id}/events` (`entry`, `live`, `queue`, `status`); `apid` calls it through `anastro-agents-client`, generated at build time from that document. Thread tokens (§17.4) are minted by `apid` on a Unix socket only the sidecar's group can reach (`/run/anastro-agents-api/apid.sock`, `POST /v1/threads/{id}/token`, `x-roles: agents`): random, hashed in `threads.tokens`, valid for an hour, renewed at two thirds of that. Nix bundles the sidecar with its dependencies (`nix/agents.nix`, `pnpm build`: esbuild, the dependencies a fixed-output derivation of the workspace's `pnpm-lock.yaml`) and runs it on the image's Node; `machined` starts `anastro-agents.service` beside `apid` when `[pidurable] enabled`, rendering its database URL and `apid`'s socket into `/run/anastro/agents/agents.env`, in `anastro-agents.slice` with CPU and memory limits. Vitest runs the storage conformance suite, the host (answers, tools with their idempotency keys, approvals, switching access modes, rollback and roll-forward, forks, attachments, switching models, task lists (§14.11), efforts and fast mode as a local fake gateway receives them, a thread answering on Responses and then Messages, compacting on request and before a message, the queue and its edits, takeover of a stalled sidecar's session) and the internal API (event streams, validation, forwarding between two sidecars) against real Postgres. `just kvm-e2e` runs the unit from the node image's module, with its model calls going through the gateway to a fake model (§16.3). Not yet: the `agents` role on worker hosts.

### 14.10 Crash recovery

| What dies | What happens |
|---|---|
| `anastro-agents` process or node | Another node claims the thread; Pi resumes from its last checkpoint; streaming model calls retry. |
| Machine host mid-`bash` | The step has `fs_before` but no result. Pi records an interrupted result; the machine is resumed on another host from its last committed snapshot; the agent decides what to do next. Commands are never re-run automatically. |
| Machine host while idle | The machine is resumed elsewhere from its head snapshot on next use. |
| A tool call reached `anastrod` but the response was lost | The retry carries the same idempotency key; `anastrod` returns the recorded result. |

What's built so far: a bash call is recorded under its idempotency key before it runs (default: a new key per call), and a retry with the key gets the recorded result, waiting for it if the first call is still running; the command never runs twice, and the guest agent refuses a second exec of the run's session too. One whose host or stream goes away first is recorded as interrupted, unless the machine live-moved: then its output goes on from the new host (§13.7). When a host is lost, its bash runs are interrupted in the same transaction, its running machines go back to pending and are placed elsewhere, and its stopped ones lose their host. A moved machine with a workspace resumes from its branch's last Portable snapshot: `schedd` fences the lost host's lease, so the new host's `AcquireLease` takes the branch over and anything the old one sealed after it becomes Orphaned (§13.7); one without a workspace starts again from its environment, without its files. A lost host that comes back gets a desired set without them, and destroys its copies, so a machine is never meant to run on two hosts; its fenced lease means a partitioned copy can't commit.

---

What's built so far: a sidecar that dies or stalls is replaced as above: every sidecar looks every 5 s for sessions with unfinished tasks and no live lease, claims them and resumes them. Pi Durable resumes each task from its last checkpoint; a `bash` (or any call not `replay: "safe"`) that was running gets an interrupted result, and the model decides what to do; `machine_list`, `fs_checkpoint` and `fs_diff` are `replay: "safe"` and run again, and so is `user_ask`, which goes on waiting for the same question. The tests restart the sidecar while a thread waits on a question and answer it on the new one. A sidecar stopping cleanly releases its leases so another takes its threads over at once. The tests take a session over from a sidecar whose lease lapsed mid-`bash`, see the command run once and the old holder let go. An `apid` that stops mid-call leaves nobody to finish the call's record, so each call records the node whose `apid` runs it (`bash_runs.apid_node`, migration 0016), and `apid` starting again marks the calls it left running interrupted; the sidecar asks again with the call's key once `apid` answers, and gets that record (the command itself may have run on to its end in the machine). `just kvm-e2e` restarts the sidecar, restarts `apid` and kills `apid` while a thread's command runs, and checks the thread goes on and the command ran once (§16.3). Not yet: a machine host dying under a thread end to end (the machine API's tests cover it with fake hosts), and streaming model calls retrying after a takeover beyond what Pi Durable's own retry does.

### 14.11 Task lists

For work of several steps the agent keeps a task list, which the person watches as it changes. Every task runs the same way: there is no separate planning mode, and nothing waits on a plan being approved.

- **`todo.update`** (`{explanation?, steps: [{step, status}]}`, every step each time, its status `pending`, `in_progress` or `completed`, at most one in progress) records the list in the conversation's `anastro.plan` document and an `anastro.todos` entry (`{explanation?, steps, updatedAt}`) when it changes; the model reads back "Tasks updated: 2 of 5 complete." It's `replay: "safe"`.
- The document is rewindable and forks as of the fork's entry, so a rollback or a fork sees the tasks the thread had there. `GET /v1/threads/{id}` and the status event carry the branch's latest `todos` (`{explanation?, steps, updated_at}`).
- **Older threads' plans.** Threads from before plan mode was removed may have `anastro.plan` entries (`{id, callId, markdown, proposedAt}`), the plans their agent proposed with `plan_propose`, and `plan_update` calls, the tool's earlier name. The UI still shows the plans as read-only cards (§15.3); nothing implements them. Migration 0027 dropped `pi.threads.mode`.

What's built so far: all of the above. The tool is `agents/src/todos.ts`; the document keeps its plan-mode name, so existing threads keep their task lists. `anastroctl thread get` prints the tasks. The sidecar's tests keep a task list and fork before and after it; `apid`'s show it on a thread.

### 14.12 Deleting a thread

Archiving keeps a thread to read; **deleting** one removes it for good. `DELETE /v1/threads/{id}` (`?destroy_machines=true` to destroy its machines too) is for the project's editors, as archiving is (§18.5), and works on archived threads as well:

1. **Its work stops.** The sidecar aborts its run as an abort does, so a running `bash` is interrupted and what it left is checkpointed (§14.6).
2. **Its machines are let go.** Each machine attached to it is detached and left as it was: in the project, for anyone to attach, and running until idle spin-down if it was running (§14.2). With `destroy_machines` they're destroyed instead, after a last checkpoint, as T3 Code offers to remove a deleted thread's worktree. Machines it made and detached earlier aren't its any more and are left alone.
3. **It's gone.** Its row in `threads.threads` is deleted, and with it its tokens, so calls as the thread stop at once (§18.4), and its checkpoint links, which releases the snapshots only they kept (§13.11); its side branches and queued messages go too. It leaves every list, and every call naming it is a 404. Its model use stays in `inference.usage`, which is the org's accounting.
4. **Its side chats go with it** (§14.14): each is deleted first, the same way, its machines detached or destroyed as the thread's are; the answer lists them (`side_chats`).
5. **Its forks keep working.** A thread and the threads forked from it are conversations of one Pi session (§14.7), and a fork's conversation reads its parent's entries up to the fork point. So the sidecar forgets the deleted thread but keeps its conversations while any other thread of the session remains, and deletes the session, with all of Pi's rows for it, along with its last thread. A fork's machines are copies with links of their own (§14.7), so its rollbacks and forks don't need the deleted thread; it just no longer names where it came from (`forked_from` becomes null). Deleting a fork leaves its parent as it was.
6. **It's recorded.** A `thread.deleted` event (`{org, project, title, by}`), beside the gate's audit record of the call (§18.7), says who deleted what. Nothing else of the thread is kept: no retention window and no undo. Archive a thread to keep it.

In the UI, **Delete thread** is the last of the thread's actions (the title's menu) and of a thread's right-click menu in the sidebar. As T3 Code does, it asks first, `Delete thread "<title>"?`, "This permanently clears conversation history for this thread.", and offers the machines: the dialog names those attached and that they're detached and keep running in the project, with a switch to destroy them too. A thread that's working can't be archived from the menu but can be deleted, which stops it. Deleting the thread you're on goes to the project's next thread, or to the project when it has none. T3 Code has no shortcut for deleting a thread (its `⌘⌫` belongs to the terminal), and neither does Anastro.

What's built so far: all of the above. The sidecar's `DELETE /threads/{id}` is forwarded to the sidecar holding the session like its other requests (§14.9): it aborts the conversation, deletes the `pi.threads` row (its `pi.branches` and `pi.queued` rows go with it) and, when no thread is left in the session, closes the session and deletes its `pi.sessions` row, which takes every other `pi` row of it (a request forwarded to the holder goes too, which the forwarding sidecar takes as done). Deleting a thread it doesn't know is a no-op, so asking again after a failure part way finishes the job. `apid` calls the sidecar first, so nothing of the thread runs on the machines it lets go, then detaches or destroys them, then deletes the row and writes the event in one transaction; it answers with `{id, detached, destroyed}`. `anastroctl thread delete <thread> [--destroy-machines]` prints what became of each machine. The sidecar's tests delete a fork's parent while the fork goes on reading the entries they share and answering, then the fork, and find nothing of the session left; abort a deleted thread's running `bash`; and delete through a sidecar that doesn't hold the session. The API's test has viewers refused, the machines detached and still running or destroyed, the tokens, links and list entry gone, the fork still there and the event. Deleting a thread also collects conversations and documents no surviving fork or task reaches, under the session lease.

### 14.13 Clearing the context

`/clear`, as in T3 Code, starts the thread over without leaving it: the next message starts a **new context**. The thread keeps its ID, title, settings, access, machines, task list and its whole log, which stays on screen; the agent just no longer sees what came before. It's Pi Durable's reset (`Conversation.reset()`): a `pi.reset` entry with `head: "self"`, so the model's context runs from it onward, and the entries before it stay in storage, in forks and in rollbacks. Rolling back to an entry before the reset therefore brings the old context back too.

As T3 Code arms a fresh session for the next message, a clear waits for one:

1. `POST /v1/threads/{id}/clear` (editors, §18.5) marks the thread `clear_pending`. Only while it's idle (or its last run failed), so nothing running is cut off (Pi's reset ends a run at its next tool boundary); a working or archived thread, or one with nothing in its log yet, is a 409. Clearing again while one is pending changes nothing.
2. The next message (`/messages` or `/steer`, from anyone) takes it, once: the sidecar clears the flag in `pi.threads` and resets the conversation before admitting the message, so the message is the new context's first. A compaction that message asked for is skipped, as the reset hides what it would summarize. A retried submit (same `request_id`) finds no clear pending and is admitted once, as before.
3. **Undo** while nothing was sent since: `POST /v1/threads/{id}/clear/undo` withdraws it, and the next message goes on in the context the thread had. Once a message has taken the clear there is nothing pending, and undo is a 409; a rollback to before the reset is the way back then.

`GET /v1/threads/{id}` and the status event carry `clear_pending`. Both calls are audited by the gate like every mutating call (§18.7). In the UI, `/clear` (in the composer's `/` menu while the thread is idle and has messages, or sent as the whole message) arms it; while it's pending the composer shows T3 Code's banner, "Your next message starts a fresh session · The agent won't see earlier messages in this thread.", with **Keep the current session** (undo). In the log the reset is a **New session** divider before the message that started it, which a finished turn's fold leaves in sight. `anastroctl thread clear <thread> [--undo]`.

What's built so far: all of the above. `pi.threads.clear_pending` is migration 0028; the sidecar's `clear` and `undo_clear` are forwarded to the session's holder like its other requests (§14.9). The sidecar's tests check that the model's next request holds only the new message, that undo and a taken clear behave as above, that a thread waiting on an approval refuses a clear, and the forwarding; `apid`'s check the roles, `clear_pending` on the thread and the audit records.

### 14.14 Side chats

A **side chat** (T3 Code's `/side`, and `/btw`) asks a question beside a thread without disturbing it: a child thread that forks the thread's context at that point and goes on by itself, while the thread keeps working. It's a fork (§14.7) with a link back: `POST /v1/threads/{id}/fork` with `{side_chat: true, message?}`.

- **Where it forks.** Without `at_entry`, at the thread's latest stable point (§14.7), so a side chat starts while the thread runs, waits on an approval or is mid tool call; it sees the conversation up to its last answered call.
- **What it inherits.** Everything a fork does: the thread's access mode, model, effort and fast mode, and stopped copies of the machines linked at the entry, which start only if the side chat uses them (so it can read the files as they were, without touching the thread's machines). It acts as the person who started it.
- **Where it's listed.** `threads.threads.side_of` names its thread (migration 0028), and `forked_from`/`forked_at_entry` where it forked. Side chats are left out of `GET /v1/threads?project=`, so the sidebar, the palette and `@` mentions don't list them, as T3 Code hides them from its sidebar; `GET /v1/threads/{id}/side-chats` lists a thread's, newest first. A side chat is otherwise a thread: it can be opened in full, steered, rolled back, forked as a plain thread and deleted.
- **What it can't do.** Start side chats of its own (409, as T3 Code refuses), or start from an archived thread.
- **Its question.** With `message`, apid sends it once the fork is made (`request_id` `fork:<id>`), and a side chat whose question couldn't be sent is deleted, with its machine copies, rather than left empty. Its title is the question's first line (80 characters at most), or "Side chat".
- **Its lifetime.** Deleting the thread deletes its side chats (§14.12). Archiving the thread leaves them.

In the UI, `/side <question>` or `/btw <question>` as the whole message (text only) starts one, from the composer's `/` menu too (it puts `/side ` in the message), refused with T3 Code's reasons ("Side chats cannot start side chats.", "Side chats start after the first message.") while it can't; "+" in the right panel has **Side chat** (`S`), which starts one with no question. Either opens it in a **side chat tab** of the thread's panel (kept with the thread's other tabs): its title, **Open as a thread**, **Delete** (T3 Code's "Delete side chat …?", offering to destroy its machines) and close over a compact chat of its own, the timeline from where it forked with "Side chat from the thread at this point" above it, and a composer with its approvals and questions. The tab's icon shows its state as T3 Code's does: a dot while it runs, an accent dot while it needs an approval or an answer, and its name says which. Closing the tab of a side chat nothing was asked in deletes it, as T3 Code drops an unused one. The thread's header lists its side chats once it has some ("Side chats · 1 running"), each opening its tab, in place of T3 Code's thread details panel. `anastroctl thread side <thread> "<question>"` and `thread side-chats <thread>`.

What's built so far: all of the above but merging a side chat's answer back into its thread (T3 Code's Bring back). The sidecar's tests fork a side chat while its thread waits on an approval and see it take the entry before the unanswered call and the thread's access; `apid`'s check the listing, the title, the question sent, the refusal of a nested side chat and deletion with the thread; the UI's check `/side` while the thread works, the tab's state and pane, the header's list, the refusals and the "+" side chat deleted on close.

### 14.15 Each person's threads

A thread is shared by everyone in its project, but where it sits in your list is yours: each person **pins**, **settles** and **snoozes** threads for themselves, and has their own **unread** marks, as T3 Code has for its one user. They're kept per person and thread in `threads.thread_user_state` (migration 0028; no row is the default), and anyone who may see the thread may set their own, viewers too (§18.5); no one sees or changes another's.

- **Activity.** A thread's `last_activity_at` is when its run state last changed (it started or stopped working, waited on someone, failed), or when it was created: in practice its latest reply. Its `latest_entry` is the newest entry on its current branch.
- **Pinned** threads stay at the top, in the order you give them (`pin_order`, lowest first); a new pin goes after your others. Pinned threads never settle by themselves.
- **Active** threads, the rest, keep the order you give them by dragging (`active_order`, lowest first, migration 0101), running or not: those you haven't placed come first, newest first, and activity never moves one.
- **Settled** threads are done for now. You settle one by hand (`settled_at`), which also wakes it if snoozed, and it stays settled **until its next activity**, which un-settles it. Un-settling one by hand (`unsettled_at`) keeps it from settling by itself, again until its next activity. A thread idle for some days (7 by default, 1 to 90, or never; a setting of each browser, as T3 Code's `sidebarAutoSettleAfterDays` is) settles by itself unless it's pinned, un-settled since its last activity, or set never to (`auto_settle: false`); a snooze that ended counts as activity. Once everyone with a thread in their sidebar (a member with their own state of it) has had it settled for `[threads] archive_after_settled` (14 days by default, `"off"` for never), `apid` archives it, which spins its machines down and, `[machines] destroy_after_archive` later, destroys the ones it made (§14.2). Settling by hand counts from when you did; being left to settle by itself counts from the thread's last activity, since the browser's days aren't known to the server; pinned, snoozed or un-settled, it stays. Only idle or failed top-level threads are archived this way, not sub-agents or side chats.
- **Snoozed** threads are out of the way until `snoozed_until`, which un-settles them; one that starts waiting on a person, or fails, shows again before then. Once the time passes the thread "woke" until you look at it.
- **Unread.** Opening a thread marks it seen up to its newest entry (`last_seen_entry`), and so does its work stopping while you look, or coming back to its tab; it's unread when it has a newer entry, which shows as "Done" in the list. A thread you've never opened isn't unread. Mark unread sets you back one entry.

What's built so far: all of the above. `PATCH /v1/threads/{id}/state` sets yours (§15.5), and the threads `GET /v1/threads` and `GET /v1/threads/{id}` return carry them as you see them: `settled_at` and `unsettled_at` only until the thread's next activity, `unread` from your mark and its `latest_entry`. The sidecar records what a waiting thread waits on (`pi.threads.waiting_on`, `approval` or `question`) with its status, for the list's labels. `apid`'s tests pin, settle, snooze and read one thread as two people.

### 14.16 Sub-agents

A thread's agent can hand self-contained parts of its work to **sub-agents**: threads of their own, each in a fresh context (it doesn't see the parent's conversation, only its task), on any model the org's inference accounts serve, so a Claude thread can hand a focused change to a Codex model and the other way round. Several can work at once while the parent goes on, and the parent waits for their answers when it needs them.

- **What one is.** A thread in the parent's project, acting as the parent's user with the parent's access mode (so a supervised parent's sub-agents ask for approval too), linked to it (`threads.threads.spawned_by`, and `spawned_call`, the tool call that started it). It's given its task as its first message and works like any thread; people can open it, steer it and answer its questions.
- **Its machines.** By default, a stopped copy of each machine attached to the parent, as it is now (a machine has one writer, §14.3), so its changes don't reach the parent's files: it pushes a branch or reports back. With `machines: none`, none. The parent can **lend** it machines instead: detached from the parent and attached to the sub-agent until it's done, failed or cancelled, then given back (`threads.lent_machines`).
- **The agent's tools.** `agent_models` lists the models it can pick. `agent_spawn({task, model?, title?, effort?, machines?, lend?})` starts one and returns at once. `agent_wait({ids, timeout_secs?})` blocks until those named are done, failed or cancelled (one waiting on a person is still at work), returning each one's answer, failure and what it gave back; it's a durable read, so it survives a sidecar or apid restart. `agent_message` sends one a follow-up, `agent_cancel` stops it (lent machines come back), `agent_list` shows them all. The system prompt says when to use them.
- **Limits.** At most three deep (a sub-agent's sub-agent's sub-agent), and six at work per thread at once; the rest are refused (409) with why. A retried `agent_spawn` (the same `Idempotency-Key`) starts no second one. A sub-agent outlives its parent's deletion as a thread of its own.
- **API.** `POST /v1/threads/{id}/subagents` (`SpawnSubagent`; 201, or 200 for a call that already started one), `GET /v1/threads/{id}/subagents`, `GET /v1/threads/{id}/subagents/{child}?wait_secs=` (at most 50 s, until it stops working), `POST …/{child}/messages` and `…/{child}/cancel`. A thread's token reaches only its own sub-agents; project editors reach any thread's. Each returns a `Subagent`: the thread, its status (`running`, `waiting`, `done`, `failed`, `cancelled`), its latest answer, why it failed, its machines and the lent ones it gave back.
- **In the UI, as T3 Code shows them.** Sub-agents have no row in the sidebar (as side chats don't); while one is open, its nearest listed ancestor's row is the current one. In the parent's timeline each `agent_spawn` is a row: the provider's mark with a status dot (blue at work, green done, red failed, grey stopped), its title, its answer as one plain line or where it is, its status (`Running`, `Waiting`, `Completed`, `Failed`, `Stopped`), how long it's been at it, and a chevron opening it; several started together are one row, "N subagents · 2 working · 1 done", up to three marks stacked, that opens to them, faded once none is at work. Under the parent's timeline, "Subagent needs approval", "Subagent needs input" or "N subagents need you", each linking the sub-agent with "Open approval" or "Open question". A sub-agent's header crumbs are `Project / Parent / Sub-agent` (the parent's title giving way to "..." when tight, its button "Open parent thread: {title}"); atop its timeline, "Subagent of · {parent}" with "Open parent thread"; over its composer, its provider's mark, its model, "Working 1m 2s" or "Completed in 3m", and **Open parent**. The details card's Lineage lists the "Parent agent" and each "Subagent" with its status.

Each pending approval of a thread's sub-agents, at any depth, is also over the parent's composer, "Approval needed from {sub-agent}" with the usual actions, decided on the sub-agent's own thread (T3 Code's ChildThreadApprovals); questions are answered in the sub-agent. The thread list carries what any of a thread's sub-agents waits on (`subagent_waiting_on`), so its sidebar row says Approval or Input over its own work. Hovering a sub-agent's row shows its model and provider, effort, status, elapsed time, machines and answer.

What's built so far: all of the above (migration 0034, `crates/api/src/cluster/subagents.rs`, `agents/src/subagents.ts`, `web/src/components/chat/subagents.tsx`); `just kvm-e2e` has a thread's agent start a sub-agent through the real sidecar, apid and gateway, checks its copy of the thread's machine, and waits for its answer (§16.3). Not yet: sub-agents' usage counted against a budget of the parent's (it's counted per thread, §17.3), and sub-agents in another cluster.

## 15. Web UI

### 15.1 Shipping

- The UI is a **Vite + React** single-page app in `web/`, built by Nix and **embedded in `anastrod`**, served by `apid` at `/`. UI and API versions therefore always match, and the UI is same-origin with the API (no CORS).
- Opened through a device (§18.2): `anastroctl ui` or the apps, which forward the node's API over iroh to `localhost`.
- **Stack:**
  - React 19, TypeScript, Vite.
  - TanStack Router and TanStack Query; the API client is generated from the OpenAPI documents (§5.3), with no hand-written fetch calls.
  - Tailwind CSS v4 and shadcn/ui (Radix primitives) for components; `cmdk` for the command palette; Motion for transitions.
  - xterm.js for terminals; Shiki for syntax highlighting in a unified/split diff viewer.
  - Live updates over SSE; Zustand only for local UI state such as composer drafts.
- **Design direction:** modern and sleek in the T3 Code / Linear mould. Dark-first with a polished light mode, one accent color on a neutral palette, a geometric sans plus a mono, dense but calm layouts, keyboard-first (`⌘K` palette, `j`/`k` navigation, `⌘↵` send), optimistic updates, skeletons instead of spinners, and streaming text that never jumps the layout.

What's built so far: `web/` with React 19, TanStack Router and Query, the `openapi-fetch` client generated from `api/openapi/cluster.json`, Tailwind v4 (Geist and Geist Mono, one accent, dark by default with a light mode), Base UI under the components in `web/src/components/ui` (its autocomplete under the `⌘K` palette in place of `cmdk`, as T3 Code builds it), Zustand for the current org, the inspector and composer drafts, xterm.js and Pierre's diff and tree views (`@pierre/diffs`, `@pierre/trees`; each loaded when its tab opens) and lucide icons. Nix builds `web/` (`nix/web.nix`: `pnpm build`, its dependencies fetched by `fetchPnpmDeps` under a fixed hash, so a lockfile change needs a new `pnpmDeps.hash`) and the package embeds it: `crates/api/build.rs` takes the build `ANASTRO_UI_DIST` names into the binary, and `apid` serves it at `/`, same-origin with the API. A cargo build without `ANASTRO_UI_DIST` has no UI, and `/` says so; `apid --ui-dir` (`services.anastro.apid.uiDir`) serves a directory instead, read on each request (the dev cluster does). Paths outside `assets/` with no file extension are the app's routes and get `index.html`; Vite's hashed `assets/` are cached for a year (`immutable`), the rest revalidated (`no-cache`), and HTML can't be framed (`X-Frame-Options: DENY`, `frame-ancestors 'none'`). `anastroctl ui [--listen <addr>] [--no-open]` opens the UI signed in as you on a fresh `http://<128-bit nonce>.anastro.localhost:<ephemeral port>` origin. The loopback proxy forwards every request (WebSockets too) over iroh as the device, which is the credential, so the browser's cookies, `Authorization` and `Origin` don't go on and the node's `Set-Cookie`s don't come back. It holds the chosen port on both `127.0.0.1` and `::1` and accepts only its exact generated `Host` and `Origin`. A fresh hostname and port keep a stale service worker, cookie, HTTP-auth cache and local storage from an earlier launch out of the new origin. A connector's OAuth redirects to the exact generated origin. Anything that reaches the port would act as you, so the printed link carries a random one-time code, which the proxy exchanges for a random session cookie (`anastro_ui`, `HttpOnly`, `SameSite=Lax`, host-only) and a redirect to `/`. Browsers send it on fetches and WebSocket handshakes alike; WKWebView sends no HTTP authentication on a WebSocket handshake, which is why it isn't HTTP Basic. Cookies ignore the port, but a host-only cookie on the unguessable hostname reaches no other local port unless something already knows the nonce. It is `Lax` because an MCP provider sends the browser back to the callback from its own site. The proxy checks Fetch Metadata; limits address-bar and cross-site top-level navigation to UI pages; refuses API routes loaded as images, scripts, or documents; and requires same-origin, non-navigation provenance for state-changing methods. The sign-in URL also accepts a native desktop navigation that omits Fetch Metadata. A WebSocket handshake carries no Fetch Metadata in browsers, so it needs the cookie, the proxy's exact `Origin` (which pages can't set) and a cluster API path. No other authenticated request may omit browser provenance. Signing out invalidates the session in the proxy and expires its cookie; the device stays signed in. The `single` VM test checks the embedded UI, a client route and `anastroctl ui`. `just web` runs Vite, which proxies `/v1` (WebSockets too) to `just apid`. Browsers don't sign in (§18.2): the UI is the device's that opened it, and a 401 anywhere (the proxy signed the browser out) shows how to open it again. Vitest and Testing Library test the pages against a fake `apid` (`pnpm test`); `just web-e2e` builds the UI and runs Playwright tests against `machined` and `apid` serving it, with the agents sidecar and a scratch database, in the installed Chrome, each browser signed in through its own `anastroctl ui` as the first admin's device: create a project, start a thread and see its message come back over the event stream, create a machine, attach it to the thread, detach and destroy it, sign out. Not yet: compressed assets, Motion and Shiki, and optimistic updates (actions wait for `apid`'s answer).

### 15.2 Layout

Like T3 Code, a three-panel layout: projects, threads and machines on the left, the conversation in the middle, and a tabbed inspector on the right.

```
┌─────────────────┬──────────────────────────────────────────┬──────────────────────┐
│ ⌘K  Search      │ Fix flaky auth test           [Fork] [⟲] │ Diff │ Files │ Term  │
│                 │ ⬢ auth-repro · cp1 ●  ⬢ bench · stopped  │ Plan │ Machine       │
│ ▾ api-server    │                                          │                      │
│   ● Fix flaky…  │  you    The auth test fails ~1 in 10…    │  turn 4 · auth-repro │
│   ○ Release no… │  agent  Plan: 1. reproduce 2. …          │  src/auth.ts  +12 −4 │
│ ▸ ios-app       │         ▸ machine.create auth-repro  ✓   │  ┌────────────────┐  │
│                 │         ▸ bash auth-repro  pnpm test ✓   │  │ split diff …   │  │
│ Machines (3)    │  ⏸ approve  git push origin fix-auth     │  └────────────────┘  │
│   ⬢ auth-repro  │         [Approve] [Deny] [Always allow]  │                      │
│   ⬢ bench       │  ── turn 4 · auth-repro a91c… ✓ ──       │                      │
│   ⬢ scratch     │                                          │                      │
│ Ops             │ ┌──────────────────────────────────────┐ │                      │
│   Fleet · Audit │ │ Steer or reply…                      │ │                      │
│                 │ │ gpt-5 ▾ · plan ▾ · supervised ▾   ⌘↵ │ │                      │
│                 │ └──────────────────────────────────────┘ │                      │
└─────────────────┴──────────────────────────────────────────┴──────────────────────┘
```

A new thread has no machine chips; they appear when the agent (or you) creates or attaches one.

### 15.3 Concepts

| UI concept | Backed by |
|---|---|
| **Project** | A unit of sharing: members, default environment (Nix config or macOS profile) and capabilities for new machines, repositories from the org's GitHub installations, secret bindings to 1Password (§19), quick actions |
| **Thread** | A conversation (§14). Starts with no machines; shows chips for the machines attached to it |
| **Machine** | A sandbox with its own workspace (§14.1), attached to at most one thread. Chips and the Machines page show state, host, attached thread, owner and creator, with spin down, detach, attach-to-thread, open terminal and destroy actions |
| **Turn** | One user message and the agent's work; every committing step shows the machine it changed and its new snapshot |
| **Turn diff** | `Fs.Diff(fs_before, fs_after)` for each machine the turn changed, computed on a worker host (§13.11) |
| **Steer** | Typing while the agent is busy steers it (`next_round`); `⌥↵` interrupts and steers (§14.6) |
| **Rollback to here** / **Fork from here** | On any turn; restores the conversation and its machines together (§14.7); abandoned turns appear as a collapsible side branch |
| **Clear** | `/clear`: the next message starts a fresh session in the same thread; undone until then (§14.13) |
| **Side chat** | `/side` or `/btw`: a question asked in a fork of the thread's context, in a right panel tab, while the thread keeps working (§14.14) |
| **Approvals** | Supervised mode pauses on tool calls and commands that need approval; full access skips them; per-project allowlists ("always allow `pnpm test`") |
| **Questions** | The agent asks (`user.ask`, §14.6) and waits, in either mode: the composer shows each question with its options and room for your own answer; the log keeps the answers |
| **Task list** | The steps of the work, which the agent keeps as it goes, each pending, in progress or completed (§14.11) |
| **Terminal** | A WebSocket PTY into a machine; changes are captured at the machine's next checkpoint and recorded in the attached thread's log |
| **Browser** | The machine's headless Chromium in the right panel's Browser tab, shared with the agent's browser tools: you watch the agent use it, and use it yourself |
| **Quick actions** | Named project commands (`pnpm dev`) you can run on any machine in the project |
| **Commit / PR** | Verified commits and PRs through the org's GitHub App, or `git push` from a machine with a repository-scoped token (§19.1–§19.3); PR and CI status show on the thread |
| **Pull requests** | The ones linked to the thread, by you or its agent (§19.1): the Linked pull requests tab lists them, and a Pull request tab reviews, merges, closes or reopens one, as you on GitHub when your account is linked, else as the app |
| **Move** | Move a machine to another host or a Mac with a capability (§13.7) |
| **Inference** | Org settings → Inference: the org's linked accounts with status, plan, usage windows, Re-authenticate / Test / Set default / Remove; the composer's model picker shows account + model and usage (§17) |
| **Org settings** | Integrations (GitHub installations, 1Password connections and write vault), git identity and branch policy, members, inference defaults |
| **Connectors** | Settings → Connectors: the org's remote MCP servers, your connection to each, their tools; MCP calls in the work log under the server's name (§19.9) |
| **Secret approvals** | Cards for first-use secret access and for agent saves, showing names, vaults and the producing command, never values (§19.5, §19.7) |
| **Members and access** | Settings → Members (invites, roles), project member lists, Settings → Devices, API keys and service accounts (§18) |
| **Ops** | Fleet, storage and lineage graph, leases, scheduler decisions, audit log |

**One-off threads.** Start without creating a named project from the sidebar, Welcome page, command palette, or the draft's project picker. Draft text and attachments follow the picker. One-off threads have normal history, machines, approvals, forks, and archiving. `POST /v1/orgs/{org}/one-off-project` resolves an automatic scope for the calling user in that org, creating it and its owner membership atomically. Concurrent opens reuse it, with one scope per user per org (`auth.projects.one_off_for`, migration 0042). Existing project permissions apply, including org owners' and admins' access. The UI shows it separately from named projects and includes its archived threads. Prompt links without a project open a one-off draft. `anastroctl thread create` and `thread list` use this scope when no project is configured; `--one-off` overrides a context project.

What's built so far, against the API as it is: the org switcher (once you're in more than one org; the URL's project picks its org) and each org's projects, with new projects created inline, each a folder its chevron opens and closes on its own (open unless you closed it, kept per account across reloads; going into a project opens its folder and nothing closes on its own, and a closed folder still shows the thread you're on, as T3 Code's); each open folder's threads shelved as T3 Code's sidebar shelves them (§14.15): your pinned ones first (a pin beside the title), then the active ones in your order (running ones among them, labelled Working on the row, as in T3 Code's project folders, which have no Working shelf; activity never moves one), then the **Snoozed** (with the time left to wake) and **Settled** shelves, each closed until you open it (the thread you're on still shows) with its count, Settled collected across the current org's projects and one-off threads in one shelf at the bottom of the sidebar, newest settled first, ten at a time with "Show N more"; each row shows a labelled status where it needs you or has news (Working, Waiting, Approval, Input, Failed, Woke, Done) or else the age of its latest activity, a pen when it has an unsent draft, and on hover buttons to discard the draft, pin or unpin, snooze (In 1 hour, In 3 hours, This evening, Tomorrow, Next week, or Custom… for a date and time or a duration) or wake, and settle or un-settle, with a hover card of its details; a row drags as in T3 Code's sidebar (dnd-kit, from 6 px of movement, the other rows making way, the list scrolling near its edges): among a folder's pins or active rows to reorder them, into its Pinned or Active part to pin or unpin it (where it's dropped), onto the Settled shelf to settle it, and from Settled or Snoozed back to Active to un-settle or wake it, the dragged row saying which (Pin, Unpin, Settle, Un-settle, Wake) and the Pinned and Active labels showing while it moves; dragged sideways out of the list, a row (or the picked ones with it) becomes a mention for the chat; double-click renames it in place; mod+click and shift+click pick several, for Pin, Unpin, Settle, Snooze, Mark unread and Delete of them all; a right click opens the thread's actions in T3 Code's order: Find in thread, Pin, Settle, Snooze ▸ (or Wake), Rename, Regenerate title (`POST /v1/threads/{id}/regenerate-title`, "Regenerating…" while it runs), Mark unread, Auto-settle ▸ (Follow settings or Never), Copy ▸ (Link, Thread, Thread ID: Thread copies `[title](link)`, which pastes into a composer as a mention of it), Archive thread and Delete thread (§14.12), the list shared with the thread's other menus (`web/src/lib/thread-actions.ts`); the last settle, snooze, unpin or discarded draft can be undone for 5 s from a notice at the foot of the sidebar or with `⌘Z` (outside text fields), `⌘⇧P` pins and `⌘⇧S` settles the picked threads or the one on screen (T3 Code's keys); the sidebar's search finds titles and messages in the open project (`GET /v1/threads/search`), each match with an excerpt of what you or the agent said, and opening one finds its words in the thread; `⌘B` hides the sidebar to a rail and back, and its edge drags to resize it (13 rem at least, leaving 40 rem for the chat), kept in the browser; a project's row has New thread in it, Rename project (or double-click) and Delete project on hover; `j`/`k` move between the threads as listed and `⌘⇧[`/`⌘⇧]` from anywhere, the composer too (T3 Code's; some browsers keep them for switching tabs); Settings → Threads sets auto-settle, and Settings → Archived threads lists each project's archived threads to unarchive or delete; starting a thread with its first message, under T3 Code's "What should we build in api-server?", its project a searchable picker that takes the draft along, and `⌘⇧O` to start one (T3 Code's `⌘N` is the browser's in a tab, `⌘⇧O` its other binding), in the org's one project or else picked in the palette; with no thread open, "Pick a thread to continue", and with no project T3 Code's "What should we work on?" with Add project (a name, then the new project opens; the palette has it too). The first time, with no project and before you've seen it, `/` opens **Welcome** (T3 Code's onboarding, with what applies here): Models (the org's inference accounts, else Link an account), Projects (Add project) and Tools (MCP servers), then Start or Skip for now. **`⌘P`** goes to a file on the thread's machine (the panel's when it shows one of them, else its first) at its head snapshot (T3 Code's file picker: `GET /v1/machines/{id}/files?search=`, names and paths with the match in bold), opening it in the panel's file tab; **`⌘⇧F`** searches in its files (T3 Code's project content search: `GET /v1/machines/{id}/files/grep` with Match case, Match whole word and Use regular expression, "N results in M files", the matches by file with their line numbers, `↑`/`↓` and `↵`, opening the file at the line). **`⌘⇧B`**, or the header's button, opens the thread details card (T3 Code's): Changes (on each attached machine, what the thread changed from its first committing call's snapshot to its last, files and lines, opening that diff), Lineage (the thread it was forked from and those forked from it), Side chats (§14.14, each opening in its tab), Usage (the thread's requests, input, output and cached tokens) and Context window (as the meter has it); a right-click on it, or Settings → Appearance, chooses which show (Usage and Context window are off by default), and "Choose what to show" fills an emptied one. **F6** and **⇧F6** move the focus between the sidebar, the chat and the right panel (T3 Code's workspace areas), back to where it was in each, else to the composer or the area's first control, not out of a dialog. **`⌘K`** opens T3 Code's command palette: actions (a new thread in the project or in one you pick, find in the thread, copy the thread's reference, go to file, search project contents, add a project, open usage, toggle the right panel, change appearance to System, Light or Dark, open settings) and the 12 newest threads, and a search across those, the org's projects and all their threads, best then newest first (`>` for the actions alone, Backspace out of a submenu). Settings → Notifications (T3 Code's notification mode: Off, the default, Notifications only, Sound only, or Notifications with sound; a desktop one asks the browser first and says so if it won't) tells you when one of the org's threads finishes, fails, needs approval or asks you something ("Input needed", when it waits on questions alone, from the thread's pending approvals and questions) while the tab is in the background (its threads polled every 15 s), clicking a desktop one opening it; In-app notifications adds a toast for the same while you look; and the tab title badge (on by default) counts the threads waiting on you, "(2) Anastro". **Threads** show their log as turns (`GET …/entries`, newest page first with older pages on demand, then `GET …/events` from the newest entry): your messages as bubbles of markdown (line breaks kept; the context they carry as chips that open to show it, and links to files, threads and machines as chips that open them), their images above the bubble as their own shape (one keeping its own, several one collage) opening a gallery to zoom and pan, files sent without words as cards with their kind and size, each file opening a preview with its text highlighted or downloading, a long one (over 8 lines or 600 characters) folded until "Show full message", one that steered the running work labelled "Steer" (the sidecar marks the `pi.user` entries that did with `steer`, `steer` or `promoted` for a queued one sent as a steer; "Steer · waiting to be read" while one you sent waits for the agent), back-to-back ones as one burst (tight corners between, the label once, their actions beside them where there's room), and Copy prompt link, the agent's answers as markdown with their code blocks highlighted (Pierre's shared highlighter, the diffs' themes for light and dark, loaded on first use) and a line wrap toggle on each, tables with Copy table (as Markdown or CSV), Mermaid blocks drawn once the answer is whole (their code a click away; Mermaid loaded once one shows), `<details>` blocks closed to their summary, images that open full size, math typeset by KaTeX when Settings turn it on, and links to a thread here as chips that open it in place, to a file (a path, `:12` or `#L12` citing a line) as chips that open it in Files at that line on the machine shown, with a right click to copy the path and thinking collapsed to a line of its text that opens as markdown ("(empty response)" for one with neither text nor calls), each tool call as a row that opens (by click, `↵` or space) to its command highlighted, its arguments a line each with JSON highlighted, its result and running output (JSON pretty and highlighted, an `fs_diff`'s as a diff, links clickable), the images it returned, and for a committing `bash` the files it changed with their lines added and removed, each opening the Diff tab there, groups of them summarized by what they did ("Ran 3 commands and created 1 machine", the icon by kind) and opening into a list capped near 18rem that fades at its edges, the live group as one row with the latest thought above the running call, a committing `bash` step's machine and `fs_after` snapshot, a finished turn's work folded into "Worked for 12s" ("You stopped after 8s" when stopped) that opens to show it, work an interrupting steer cut off before it answered folded as "Superseded attempt · Cut off by a steer", a model or effort switch between answers as a divider naming what changed ("gpt-5 high → claude-opus medium", from the answers' `model` and `thinkingLevel`), a model call refused for a usage limit as a warning saying when to retry ("Usage limit reached. Retry after 3:00 PM (Europe/Berlin).", from the gateway's 429 problem), the files a finished turn changed on each machine under its answer (a tree with lines added and removed, from the turn's calls' snapshots) opening the Diff tab at that turn, where a call waits for approval and the decisions, the streaming answer, and a model call being retried, each message, answer, step and folded group showing on hover when it happened (the full date in a tooltip, from the Pi messages' `timestamp`), following the newest while you're at the bottom, with a "Scroll to end" pill once you read back ("· 2 queued" while messages wait), and opening where you left it reading back (for the session); a message you send shows at once, until the log has it; a polite live region tells a screen reader when the open thread needs approval or your input, and when its work is done, stopped or failed; why a run ended without an answer shows as a banner over the top of the chat until you dismiss it (for the session); a minimap down the left edge has a strip per message you sent, to read on hover and jump back to. `⌘F` finds in the thread (T3 Code's find bar: the match count, previous and next by button or `↵`/`⇧↵`, Escape to close), in your messages and the answers, matches highlighted where the browser has CSS highlights, opening a folded turn or message to show the one it's on. A one-line shell block in a finished answer has Run, which types it into the terminal drawer's terminal you're in, on the drawer's machine if it's running (else the machine shown, or the first running one attached), and opens the drawer there. Copying a message says "Copied!" at the button. Letting go of a selection in an answer offers Cite and Comment (T3 Code's selection toolbar): Cite quotes it at the end of the thread's draft under "Assistant quote (entry N):", Comment with what you write about it after the quote; a quote's chip in your message has Go to source, which scrolls to the answer it's from and marks it. `↵` sends (`/messages`) or, while the thread runs or waits, steers (`next_round`); `⌘↵` queues it for after the run, `⌥↵` interrupts and steers. Settings → Interface can make sending take `⌘↵` once the prompt has several lines, or always, `↵` then breaking the line. `⌘⌥↵` sends and opens a new thread's draft; on a new thread's draft `⌘↵` (or `⌘⌥↵`) starts it in the background, the draft clear for the next. While an approval waits, `↵` and the send button steer whatever the follow-up setting says, so sending declines it to redirect the agent (T3 Code's composer). Queued messages wait at the end of the timeline as T3 Code's queue, each a dashed bubble of the whole message, not sent yet (the first two of a longer one, and "Show all N queued"), to send now while the thread works, edit or remove (`/queue/{queued}/steer`, `DELETE` and `PATCH /queue/{queued}`); one you queue shows at once, "Saving" until the thread lists it. A steer you send shows at once where you sent it, after the rows the timeline had then, while the agent works on below it, until the log has it. Edit puts it in the composer, in a draft of its own so the thread's stays, with the attachments it keeps (to drop) and new ones, and the send button becomes "Update queued message"; `⌘⇧↵` sends the first now and `⌥↑` at the start of the prompt edits the last (T3 Code's bindings). One that starts before you save can't be updated (409), and what you wrote goes back to the thread's draft. A pending approval waits on top of the composer too, the oldest first (T3 Code's pending approval panel): the kind of request (a command, a machine change, another tool), 1/N when more wait, what it would run (scrolling past four lines), Decline and Approve, and "Always allow in this project" under ⋯; the log shows the call waiting there. One that arrives while you type (within 1.5 s of a keystroke) waits until you pause, leave the composer or send (T3 Code's typing guard), as a question does. The agent's questions wait there the same way (T3 Code's pending user input panel): one question at a time under its header, 1/N when there are more, its options with their descriptions (`1`–`9` pick one, unless you're typing), "Select one or more options." for a `multi_select` one, your own answer below them, Previous and Next question, then Submit answer(s); a pick on a question that takes one answer moves on by itself (and on the last, submits), the header collapses it to a line, and × dismisses it. The header says "Waiting for your answer", the log "Waiting for your answer: <question>", and once answered a row with the question and the answers ("Dismissed" for a dismissal) that opens to each question and its answer; the `user_ask` call itself isn't a row of its own. T3 Code has no shortcuts for these. The composer's footer has T3 Code's access mode select (Supervised, "Ask before commands and machine changes", or Full access), which switches the thread (`PATCH /v1/threads/{id}`) and opens with `⌘⇧A` (a browser may keep it for itself); a new thread's starts at the cluster's default (`GET /v1/threads/defaults`) and asks for the one you pick. An older thread's proposed plan (§14.11) is T3 Code's plan card in the log, read-only: a Plan badge and the plan's title, the rest as markdown, one over 900 characters or 20 lines showing its first 10 lines until Expand plan, and under ⋯ Copy to clipboard, Download as markdown (named for its title, `fix-the-flaky-test.md`) and Save to workspace, which asks for a path relative to `/workspace` and writes the file on the thread's machine shown in the panel (else its first with a workspace; greyed out without one) through that machine's `bash`, a committing call, so the file is in its next snapshot; the `plan_propose` call isn't a row of its own, and the plan stays out of its turn's "Worked for" fold. The agent's task list shows as "Tasks updated" rows (how many steps are complete, and why it changed, opening to the steps), and while the thread works or steps remain, as T3 Code's tasks badge on top of the composer: Tasks, the current step and 3/5, opening to the list. A stopped or failed thread's send button, with nothing typed, is T3 Code's Resume thread (`/retry`). Images and files attach by picker, paste or a drop anywhere on the chat ("Drop files to attach" while you drag; a file or folder dragged from Files' tree drops in as a mention, a markdown link to its path, and a thread dragged from the sidebar as one to its page, named for its title), and a paste of 32 KiB or more goes in as `pasted-text.txt` unless pasted with ⌘⇧V; a paste with nothing focused to take it goes to the composer. An image is fitted to 2000 pixels on its longest edge and re-encoded until it fits 5 MiB. The draft's attachments open a preview (images full size, text highlighted), the ones past the first five behind "+N more". A draft keeps its text and files per thread while you're elsewhere, and across a reload the files that fit in about 2 MB of storage. What the panel and the answers add to a draft is plain markdown in its text, as the agent gets it (lines from a file, a diff or a terminal fenced under where they're from and which lines, a quote as a blockquote, a mention as a link to the path); the composer shows each block as a chip above the text, to look at or take out with its ×, and each mention too, a file's opening it on the machine shown and a thread's opening the thread, as they do in your messages in the log. T3 Code's composer menu sits on top of the composer while the word at the caret starts with `@` or `/`. `@` lists the project's threads whose title matches (not this one or archived ones; at most 5, and only once you've typed something), then the thread's machines by name (a link to `machine:<name>`, which the agent reads as the name its tools take, and a chip that opens the machine in the panel; also only once you've typed something), then the files and folders of the thread's machine, the panel's when it shows one of them, searched across its head snapshot on its host (`GET /v1/machines/{id}/files?search=` by the last part of what you typed; its top folder for a bare `@`; at most 80). `/` lists `/model` (opens the model picker), `/effort` (the traits picker, for a model that has one), `/side` and `/btw` (a side chat, §14.14), `/clear` (a fresh session, §14.13), `/compact` (`POST /v1/threads/{id}/compact`; saying why not while it can't) and `/new` (a new thread in the project), all but the first two only at the start of the message. Both filter as you type, by name and then by what they do; `↑`/`↓` move, `↵` or Tab picks and Escape closes the menu for that word. A mention picked takes the word's place as a markdown link, a file's to its path and a thread's to its page (`https://…/projects/{project}/threads/{thread}`), which is how the agent gets it; a command takes its word out and runs. A thread's link pasted (its Copy link) goes in as a mention of it, named for its title. Not yet: T3 Code's chips inline in the text (the composer is a plain textarea), `#` pull requests (the panel has them, the composer doesn't yet), skills, provider commands and `/clear` (a thread has no fresh session), and a way for the agent to read a thread mentioned: it gets the title and the link. `↑` and `↓` on the first or last line recall the prompts you sent in the thread; in a markdown list Shift+`↵` starts the next item (an empty one ends the list) and Tab indents it; PageUp and PageDown page the timeline once the composer can't scroll. `⌘S` stashes the draft (up to 20, newest first, for any thread), and the "Stash" tab on the composer opens them to bring one back after what's there (`↑`/`↓`, `↵`, `⌘⌫` to delete); on an empty composer `⌘S` brings back the only one or opens the stash (in a file being edited, `⌘S` saves the file instead). Dictation (T3 Code's voice input): the mic, or `⌘⇧D`, listens through the browser's speech recognition (the Web Speech API; a browser without it shows no mic), showing what it hears and for how long, and puts it at the caret when finished (the ✓, or `⌘⇧D` again; ✕ or Escape drops it), spaced from the words either side, in the language Settings → Interface → Voice picks (the browser's by default). A prompt over 120,000 characters isn't sent and says by how much (T3 Code's limit: the API bounds a message only by its 32 MiB body). The model picker (`⌘⇧M`) sets the next message's model from the org's accounts (`GET /v1/inference/models`), as T3 Code's: Favorites and then an icon per account down its side (OpenAI's or Claude's mark by its kind), an account's starred models first, a search across them all, `⌘1`–`⌘9` to pick from what it lists and `⌘⇧↑`/`⌘⇧↓` between accounts. Beside it, T3 Code's traits picker (`⌘⇧E`) sets the next message's effort and fast mode from what the gateway knows the model takes (§17.3): Effort with the model's levels and its default marked, or Thinking On and Off for a model that only toggles it, and Fast mode On and Off where the model has one; its label is the effort with "Fast" after it ("High Fast"), or rising bars for the effort when Settings → Appearance says so, and it doesn't show for a model the gateway doesn't know; `⌘⇧.` and `⌘⇧,` step the effort up and down. A message sends `effort` and `fast` when they differ from the thread's. By the send button, T3 Code's context window meter: a ring of how much of the model's window the newest answer's request held (its reported usage; "measured on the next answer" after a compaction), red past 90%, and on hover the numbers, the thread's total processed tokens (`usage`), and **Compact context** (`/compact`, not while one runs). When the context is 75% full and the thread is idle, a toggle by the send button ("Compact 320k") makes the next send "Compact and send" (`compact: true`), and a click keeps the full history instead (T3 Code's compact and send). A compaction shows in the log as a separator, "Context compacted · 182k → 24k tokens" (the context before it and what the next request read), shimmering as "Compacting context…" while it runs. An answer can be rolled back to and any entry forked from; your message has "Edit from here" instead, rolling back to the entry before it and putting its text, files and images back in the composer. Either rollback is confirmed in a dialog first, since it restores the machines too (§14.7). Side branches are collapsed under the log and can be rolled forward to. The header has a breadcrumb (the project, which opens a new thread in it; the thread it was forked from, if any; and the title, which opens the thread's actions, the sidebar's menu (`web/src/components/thread-header.tsx`), and Fork thread from the newest entry after Copy, as a right-click anywhere on the header does; the parent's title gives way to "..." when the crumbs don't fit (T3 Code's measure: their natural widths against the room, measured again as titles, fonts or the room change); `⌘⇧C` copies the thread's reference, `[title](link)`, a toast saying so; a double-click on it renames it too, in place, `↵` or leaving the field to save and Escape not to, a blank title refused), Retry, a chip per attached machine with its state and host, whose menu has Show in panel, Open terminal, Spin down or Resume, and Detach from thread (§14.4), and a picker to attach an unattached machine; "resuming auth-repro on cp2…" shows while an attached machine is pending or starting (§15.4). **Machines** (`/machines`): every machine in the org's projects or one project, with state, host, environment, attached thread (linked), owner, creator, last activity and running time, filtered by project, attached, state, creator (thread or direct) and owner; spin down or resume, open a terminal, attach to a thread, detach and destroy; creating one in a project, with its resources, environment, variables and what it starts from, and then where it landed or why it waits. Under the chat, the width of its column (outside threads, under the page), is T3 Code's **terminal drawer** (`GET /v1/machines/{id}/terminal`): `⌘J` (from the composer or a terminal too) or the header's button shows and hides it, a machine's Terminal button (in Machines, its Machine tab or after creating it) opens it on that machine, and it's resized by dragging its top edge (180px at least, at most three quarters of the window and what leaves the chat 240px), its height kept per thread, as whether it's shown, across reloads. In a thread it's on the machine you picked for it (a picker in its toolbar once the thread has several), else the machine shown if it's running, else the first running one; one that isn't running offers Resume; outside threads it's the machine shown. Its shells and their scrollback outlast closing it, and end when you leave the thread or the machine stops or leaves it. It has several terminals on a machine, each its own shell, from "+" or `⌘⌥N` in a terminal (T3 Code's `⌘N` is the browser's), split side by side or stacked with its buttons or `⌘D` and `⌘⇧D` (`Ctrl+Alt+D` and `Ctrl+Alt+Shift+D` off a Mac, where `Ctrl+D` is the shell's), up to four in a group, and listed by group beside them once there are two; each closes from the list, the toolbar or `⌘⌥W`, asking first while a program runs in it, and one whose shell exits says "Process exited" and closes (closing the last leaves a button for a new one), while one whose connection is lost offers Reconnect, to a new shell; each is named for the program running in it (the guest's OSC 6973), else the title its shell set (OSC 0 or 2), else "Terminal N"; http(s) links open in a new tab; a right click has Add to chat, Copy, Paste, Select all and Jump to latest, and letting go of a selection offers Add to chat and Copy, Add to chat putting the selection, fenced and with its terminal and lines, at the end of the thread's draft; `Ctrl+L`, and `⌘K` on a Mac, clear it. The **right panel** (T3 Code's tabs) has the tabs you open, about the selected machine: **Diff** (a turn's or the workspace's changes between snapshots, `GET /v1/machines/{id}/diff`, with a file tree that selects the file the chat opens; each turn in the scope picker says when it finished; refreshed by its button and when the window gets focus; whitespace changes hidden by a toggle; files expanded or, as set in Settings → Interface, collapsed at first; past a diff's 1 MiB cap its other files load one at a time with `path`, four at once and more as you scroll near them or reveal one, each with a retry if it fails; lines picked with the gutter's + (a click, or a drag over several) take a comment, ⌘↵ or Comment putting it at the end of the thread's draft after the file, its lines and their rows as a hunk of their own, and it shows under the lines, with a delete, while it's in the draft), **Files** (the workspace at a snapshot, `GET /v1/machines/{id}/files`: refreshed by its button, its folders expanded or collapsed all at once, searched on the host across the whole snapshot with `search`; a file's breadcrumbs each list their folder to browse and open from, and show it in the explorer; Markdown, CSV and TSV tables and HTML (in a sandboxed frame, scripts and what it links to not loaded) shown rendered or as source; images, audio, video and PDFs shown from their bytes, read whole up to 16 MiB; a file opened at a line, `inspectFile(machine, path, line)`, scrolls to it and marks it, in its source; word wrap, the explorer and the rendered-or-source choices kept as you left them; a file's lines, picked by their numbers or the gutter, take a comment as a diff's do, fenced in the file's language; a right click on the tree has Copy mention and Add to chat, and a row dragged to the chat is a mention; Copy contents copies a text file, or its edit; a text file read whole is edited in place with Pierre's editor, as T3 Code's file preview edits, loaded on the first edit, and saved with `⌘S` or Save to the running machine's workspace, `PUT /v1/machines/{id}/files` (§13.11), as replacing what the edit began from: its tab marks it unsaved until then (T3 Code's pending dot), the edit outlives switching tabs and leaving the page asks first; a save refused because the file changed in the machine offers Overwrite, or Reload, which checkpoints the machine and edits what it holds; a newer head with the file changed replaces an edit not yet typed into and says so over one that is; and a notice above it says when the machine isn't running (with Resume; the edit is kept and Save waits) or the thread's agent is working there), **Terminal** (as T3 Code's right panel terminal: the machine's terminals of its own, others than the drawer's, which do what the drawer's do and outlast switching tabs, closing its tab and hiding the panel; the tab is named for the one you're in) and **Machine**, and a tab per file opened from Diff or Files, named for the file with the file tree's icon for it (it takes the Files tab's place; its breadcrumbs' root turns it back into Files), a tab per side chat (§14.14), and T3 Code's **Linked pull requests** and **Pull request** tabs (§19.1). Linked pull requests lists the thread's pull requests, each with its state (open, draft, closed, merged), checks, branches, author, lines added and removed and how it was linked, opening its Pull request tab; holding `⇧` shows each row's quick actions (Merge or Ready for review, Close, Reopen), and its menu copies the link, opens it on GitHub or unlinks it; with none linked it says how they get there and takes a URL or number to link. A Pull request tab (one per pull request, named `#12`) has its state, title, author, branches and size, the main action (Merge with the repository's method, picked beside it; Ready for review for a draft; Reopen), and under ⋯ Copy PR number (`⌘⇧K`, anywhere but a terminal), Copy link, Open on GitHub, Add to chat and the other actions, with a line saying who you act as on GitHub; then **Summary** (its description as markdown, its checks, and the review form: Comment, Approve or Request changes, `⌘↵` submits), **Guide** (the agent's review guide, its stops in reading order, "Written before the latest push" when the head moved; Write guide asks the thread's agent for one), **Timeline** (commits, reviews and comments, newest or oldest first, each comment with Add to chat, which puts it quoted with its author, file and line at the end of the thread's draft) and **Code** (its files in the Diff tab's view, collapsed once viewed, each with a Viewed tick when your GitHub account is linked, and lines commented on into the draft as in Diff). Without GitHub on the cluster, or without its app, both say how a cluster admin turns it on. "+" lists them as **Pull request** (`P`, the thread's newest, else the list) and **Linked pull requests** (`L`). Tabs open from "+", by click, by letter or with `⌘⌥T`; close with their × (on hover), a middle click or `⌘⌥W`; reopen, latest first, with `⌘⌥⇧T` (T3 Code's `⌘T`, `⌘W` and `⌘⇧T` are the browser's in a tab, so these add `⌥`); drag into another order; and a right click closes the tab, the others, those to its right or all (closing the last hides the panel), or copies a file tab's path. Tabs that overflow scroll by the wheel or by the arrows that show then, and to the tab shown. `⌘D` toggles Diff, opening the tab when it isn't and hiding the panel when it already shows it; `⌘⌥B` shows or hides the panel. The panel maximizes over the chat and restores (hiding it restores it too); at 980px wide or less it slides over the chat instead, closed by a click outside it or Escape. With no tab open (or no machine selected) it shows T3 Code's "Open a surface", focused, its tabs by letter (not while a dialog or menu is open), as "+" lists them, each opening on the machine shown or else the first of the thread's machines it can show, and greyed out, saying why, while none can (Terminal needs a running machine, Diff and Files one with a workspace). With Settings → Diff's "Open the diff when a turn changes files" on (off by default, as T3 Code's proactive panels), when a run you watched ends with its thread idle and a machine's latest turn changed 3 files or 50 lines, the panel opens Diff at that turn, unless you picked something in the panel during the run or Diff already shows. Diff's flask button hides test files (T3 Code's rule by path: test and spec files, test directories, mocks, fixtures and snapshots), unless one is the file asked for, as Settings → Diff's switch does. Each thread keeps its own panel across reloads: its tabs in your order and the ones you closed, the tab shown, the machine, the diff scope, whether it's maximized and the width you last dragged it to. Ops has **Fleet** (`GET /v1/hosts`, for `cluster:viewer`). A **prompt link** (`/new?prompt=…&project=…`, a message's Copy prompt link) opens a new thread in that project, else your first, with the prompt in its composer after a draft already there; hidden characters are taken out, and one of only them, or over 8,000 characters, isn't opened. **Settings** has a search over every setting (T3 Code's: `/` or `⌘F` to it, by title, page and words for it, best first, a result opening its page at its row, marked for a moment), your account, devices, API keys, **Appearance** (System, the default, follows the system's light or dark, else Light or Dark, as the sidebar's toggle and the palette set it; contrast from 50% to 200%, text and borders fading toward the background below 100% and toward black or white above it, T3 Code's `--appearance-contrast-*`; what the thread details card shows; effort in the composer as its word or as T3 Code's bars; and the interface, prompt, code and terminal fonts, each a CSS family list before the default stack), **Notifications**, **Defaults** (a new thread's model and access mode until you pick otherwise, else the org's default account's model and the cluster's default access), **Keybindings** (every command in `web/src/lib/keybindings.ts` with its keys, by group, searchable: a click on a shortcut records the next keys pressed, Enter or Save keeps them, Escape doesn't; a warning names the commands that already have them; under ⋯ Reset to default and Remove keybinding; Reset all; kept in this browser, `mod` being ⌘ on a Mac and Ctrl elsewhere; the composer's send, effort steps and terminal keys aren't in it yet), **Diff** (the default layout, whitespace, hiding test files, and opening the diff on its own), **Usage** (`⌘U`; T3 Code's usage page from `GET /v1/inference/usage?since=`: the period's tokens (past 24h, 7, 30 or 90 days), requests and cached input, each account's share, a bar per day and a table by model; just yours, or everyone's for org owners and admins; the gateway records tokens, not prices, so there's no cost), **About** (the cluster's version from `GET /v1/version`, to copy, the Welcome page, and the open-source licenses, `web/THIRD_PARTY_NOTICES.md` loaded when asked for), **Interface** (this browser's: the chat's timestamp format, its width (comfortable, wide or full) and which tool calls it shows (all, failed only, none, or zen: each turn's last answer), code blocks wrapped at first, math typeset, the send shortcut, a diff's files expanded or collapsed at first, and the terminal's font size, 8 to 20 px), the org's **Members** (roles, removal, invites, leaving) and **Inference** (link, test, reauthorize, relabel, make default and remove accounts), **Secrets** (each project's secret bindings, §19.5, with their references and when they were last read, the names its machines asked for unbound, and the machines waiting for a binding's approval, to Approve or Deny, `POST /v1/projects/{project}/secret-approvals/{approval}`) and **MCP servers** (§19.9). Machine state is polled every 3 s; there's no event stream for it. Not yet: saving by T3 Code's autosave (here a save is asked for, and each is a checkpoint), creating, renaming or deleting files from Files, dictation through an org's OpenAI account where a browser has no speech recognition (T3 Code transcribes with models of its own), audio and video attachments (a message carries images and text files), `⌘1`–`⌘9` to a thread (T3 Code's desktop app has it, its web build doesn't), adding a project from the palette or the headline's picker, ignored files dimmed in Files (a snapshot doesn't know what `.gitignore` leaves out), media past 16 MiB (no raw read to stream), quick actions, commit, move, history and restore, org and project settings beyond members, binding secrets from Settings, prices for usage, a `.gitignore` for the content search.

**Project notes.** Each project has one shared notes document, in the right panel's Notes tab (`N` in the empty panel, `⌘⌥N` anywhere): a place for its members to jot things down, written as in Apple Notes, with a title, headings, body text, bold, italic and strikethrough, bulleted and numbered lists and checklists (round checkboxes; a checked item is struck through), from a toolbar or as you type (`# `, `- `, `1. `, `[ ] `). It's **edited live**: what each person types shows for the others as they type it, with their cursor and name, and concurrent edits merge (it's a CRDT); the tab says "Live · 2 here", or that it's offline and edits sync when it's back. Viewers see it read only. **Agents read it only when allowed:** a switch in the tab, "Agents can read these notes", off until an editor turns it on; then the agent's `project_notes` tool gets the notes as Markdown. Outside a project (Machines, Fleet, Settings) the tab shows the project you were last in, as the sidebar does.

What's built so far, of board workflows: columns support explicit entry, exit, message-start and turn-completion actions, with agent starts, queued prompts, plan mode, permission changes, context reset and next/previous/chosen-column transitions. The API, CLI and web step editor share these settings; existing boards keep their step behavior. Controls apply at turn boundaries and transitions respect gates and dependencies. See `docs/boards.md` §3.1.

What's built so far, of project notes: the document is Yjs, laid out as TipTap's collaboration extension (y-prosemirror) lays a ProseMirror document out. The browser syncs it over `GET /v1/projects/{project}/notes/live`, a WebSocket speaking the y-websocket protocol (sync steps, updates, awareness), with `y-websocket` and TipTap's Collaboration and CollaborationCaret extensions (`web/src/components/notes.tsx`). `apid` keeps a room per project its editors have open (`crates/api/src/cluster/notes_live.rs`, with `yrs`): an edit applies to the room and goes to its other sockets at once, and is kept in `notes.project_note_updates`, inserted under a lock of the project's so edits commit in order, and announced on `anastro_notes`; every other apid with the room open takes it from there (and awareness, its cursors, from `anastro_notes_awareness`), so editors on different control-plane nodes see each other. An apid behind on edits that were compacted meanwhile takes the compacted state too (merging is idempotent). When a room's last editor leaves, its edits are compacted into `notes.project_notes.state` under the same lock. A viewer's edits are dropped. Notes saved whole before they were live become the document's first state once, under the lock (`crates/api/src/cluster/notes_doc.rs`, which also makes the Markdown). `GET /v1/projects/{project}/notes` is the notes as Markdown with `agent_access` and `can_edit` (a thread's token gets a 403 while `agent_access` is off); `PATCH` with `{agent_access}` sets it (editors). The agents host reads it as one of each project's threads when it refreshes their tools (at most once a minute), and the system prompt says when the notes are off for agents or empty, so the agent doesn't call `project_notes` for nothing. Not yet: agents writing to the notes, notes per thread or per person, and a notes history to go back to.

**Inline chat visuals.** The sidecar's `html_preview` checks a self-contained HTML document in a temporary browser context on an attached machine, returning a screenshot, its content height and console messages without navigating the person's Browser tab. `html_render` saves the finished document in the tool result and shows it inline outside the finished-turn work fold, including when tool calls are hidden. Its scripts, dropdowns and tabs run in an opaque-origin sandbox with no access to Anastro's DOM, cookies or storage; CSP blocks fetch, WebSocket, forms and nested frames, while allowing HTTPS image and script resources. The frame follows Anastro's theme and its content's height, capped at the requested height, with source, download and expanded views. Quoted workspace image paths in HTML, CSS and JavaScript are embedded from a single checkpoint when a machine is supplied, so the saved page survives changes to those files. HTML is limited to 256 KiB before embedding and 8 MiB afterwards, with at most 24 images, each up to 4 MiB. `image_show` reads a workspace PNG, JPEG, GIF or WebP, returns it to the model and shows it inline with a full-size preview. Markdown images under `/workspace` or at relative workspace paths load from the selected thread machine's snapshot, or its only machine, through the authenticated file API; multiple machines require selecting one in the panel. Images in one Markdown answer share a full-size gallery.

**The machine's browser.** Every machine has a headless Chromium (Playwright's `chrome-headless-shell`, with fonts, in the base guest image). The guest agent starts it on the first `GuestRequest::Browser` and keeps it while the machine runs, its profile in `/root/.cache/anastro/browser`, its DevTools port on the guest's loopback; each such connection is relayed to that port. The host agent serves it as `GET /v1/machines/{id}/browser` upgraded to the raw stream (the DevTools WebSocket's path in a header), and `apid` as a WebSocket of its own (`project:editor`) bridged to the browser's: Chrome DevTools Protocol messages pass through as they are. A live move ends the socket; clients connect again.

The agent drives it with the browser tools (§14.3), modeled on T3 Code's preview tools: `browser_open` (a URL or a port on the machine; it opens the person's Browser tab), `browser_navigate`, `browser_snapshot` (URL, title, what the page logged since the last snapshot, and its accessibility tree with a ref per element; a screenshot on request), `browser_act` (click, hover, type, press, select, scroll and answering dialogs, by ref or point, as real input events), `browser_wait_for` and `browser_evaluate` (which asks first in supervised mode). The web UI's Browser tab is a client of the same browser: it fits the page to the panel (`Emulation.setDeviceMetricsOverride`), shows `Page.startScreencast`'s frames on a canvas, sends your mouse, wheel, keys and pastes as input events, and has back, forward, reload and an address bar, the page's dialogs, light and dark emulation and clearing cookies. Before the agent acts it calls the binding the tab adds (`__anastroAgentCursor`), so the tab draws its cursor moving there and clicking. The tab opens itself on the machine a new `browser_open` call names.

The tab's DevTools is Chrome's own frontend, `devtools_app.html` from the headless shell the workspace's Playwright pins, vendored into the UI's build under `devtools/<version>/` (`web/scripts/vendor-devtools-frontend.mjs`); not taken from the machine, whose browser is the agent's and could serve anything. DevTools shows what the machine's page sends it, so a bug in it must not reach the UI. Every DevTools page is served with `Content-Security-Policy: sandbox allow-scripts allow-popups allow-popups-to-escape-sandbox allow-downloads; frame-ancestors 'self'` (by `apid`, and by the loopback proxy, which also lets its static files through without its credential); the UI frames it with the same `sandbox`, so it runs in an opaque origin with no cookies, storage or DOM of the UI's. It reaches nothing itself: its policy allows no connections, and scripts and workers from its own directory alone (`web/scripts/devtools-host.js`, run first, names the directory). The UI holds everything it needs: it opens `GET /v1/machines/{id}/browser/pages/{target}` (`project:editor`), which `apid` bridges to that page's own DevTools WebSocket (`/devtools/page/<target>`, a target ID of 32 hex digits and nothing else), and passes its messages through a `MessagePort`; it reads DevTools' own files for it, by plain paths under its directory; and it keeps its settings in `localStorage` under `devtools:`, bounded in size and cleared at sign-out. Loaded any other way, DevTools never starts. Links it opens go to a new window without an opener. Chromium makes each connection a session of its own, so DevTools open on several devices at once all receive the page's console and a pause, and a step or resume from any of them is the page's; breakpoints are each session's.

Not yet: tabs and popups (both clients use the first page; a link that opens a new window isn't shown), iframes in snapshots, file uploads and downloads, handing control between the agent and a person, recording, and browsing the machine's ports from your own browser.

Fleet's operational tabs read real APIs: backup inventory and WAL archive state with `BackupsDisabled`, OS boot completion and Postgres upgrade progress, configured object stores and DWFS collection/restore state, and the audit log (§18.7), the org's for its owners and admins or the cluster's. Views use `cluster:viewer`; taking a backup, testing a store and requesting GC require `cluster:operator`; the cluster audit log and worker removal require `cluster:admin`. Backup, image and store metadata are explicitly scoped to the node serving the page. A narrow group-restricted Unix socket connects apid to local node handlers; it exposes no restore, secret, config mutation or single-node cutover through the browser. Coordinated upgrades remain in the CLI.

### 15.4 Idle machines

Machines spin down after `[machines] idle_spin_down` without activity (§14.2), whether or not a thread is open. The next command on a stopped machine resumes it from its head snapshot, possibly on another host, and the UI shows "resuming auth-repro on cp2…" for the second or two this takes.

### 15.5 Thread and machine API

All described in `api/openapi/cluster.json`, all usable from the CLI and MCP too:

```
POST   /v1/projects                          GET /v1/projects
POST   /v1/threads                           GET /v1/threads?project=…
GET    /v1/threads/{id}                      POST /v1/threads/{id}/archive | /unarchive
DELETE /v1/threads/{id}                      # ?destroy_machines= (§14.12)
PATCH  /v1/threads/{id}/state                # yours: {pinned, pin_order, active_order, settled, snoozed_until, auto_settle, seen} (§14.13)
GET    /v1/threads/search?project=…&q=…      # titles and messages, with excerpts
POST   /v1/threads/{id}/messages             # send a message (starts work if idle)
POST   /v1/threads/{id}/steer                # {message, mode}
DELETE /v1/threads/{id}/queue/{qid}          # withdraw a queued message
POST   /v1/threads/{id}/queue/{qid}/steer    # send it now, as a steer
POST   /v1/threads/{id}/approvals/{aid}      # {decision, remember?}
POST   /v1/threads/{id}/questions/{qid}      # {answers} | {dismiss: true}
POST   /v1/threads/{id}/rollback             # {to_entry}
POST   /v1/threads/{id}/fork                 # {at_entry?, side_chat?, message?} → new thread
GET    /v1/threads/{id}/side-chats           # its side chats (§14.14)
POST   /v1/threads/{id}/clear | /clear/undo  # the next message starts a new context (§14.13)
POST   /v1/threads/{id}/abort | /retry
POST   /v1/threads/{id}/takeover             # another editor takes over; the thread then acts as them (§18.6)
GET    /v1/threads/{id}/entries              # paged log, including side branches
GET    /v1/threads/{id}/events               # SSE: entries, tool output, status, checkpoints
GET    /v1/threads/{id}/turns/{n}/diff       # per machine, computed on a worker host

POST   /v1/machines                          GET /v1/machines?project=…&attached=…&state=…
GET    /v1/machines/{id}                     DELETE /v1/machines/{id}
POST   /v1/machines/{id}/attach              # {thread}
POST   /v1/machines/{id}/detach
POST   /v1/machines/{id}/spin-down | /resume | /move
POST   /v1/machines/{id}/bash                # {cmd, commit}
GET    /v1/machines/{id}/history             # snapshots
GET    /v1/machines/{id}/files?fs_id=&path=  # a file or directory at a snapshot
PUT    /v1/machines/{id}/files?path=         # {content, expected_sha256?}: save to the running machine, then checkpoint
POST   /v1/machines/{id}/restore             # {fs_id}
GET    /v1/machines/{id}/terminal            # WebSocket (x-websocket)
POST   /v1/projects/{id}/commit | /pr        # through the GitHub App
```

The machine half is built, as §14.4 describes, plus `POST /v1/machines/{id}/signal` (signal what a bash call started) and `GET /v1/hosts`, `GET /v1/hosts/{host}`, `POST /v1/hosts/{host}/cordon | uncordon` (by host ID or node name). `bash` takes `{cmd, commit, idempotency_key, cwd, env, timeout_secs}`. The terminal WebSocket takes keystrokes as binary messages and `{"type":"resize","rows":…,"cols":…}` as text, and sends the terminal's output as binary; when the shell exits it closes with code 1000 and the reason `exited`, and any other close means the terminal was lost. Each WebSocket is a shell of its own. `POST /v1/machines/{id}/checkpoint` (`{fs_id, fs_before}`), `GET /history` and `POST /restore` are built too (§14.8), and `GET /v1/machines/{id}/diff` and `GET /v1/machines/{id}/files` (§13.11). Not yet: `/move`, `turns/{n}/diff`, and the project operations here.

What's built so far: the thread half, in `apid`: `POST /v1/threads` (`{project, title?, message?, attachments?, model?, effort?, fast?, access?}`; `access` defaults to `[threads] default_access`), `GET /v1/threads?project=&archived=&archived_only=` (each with your own state of it, §14.15), `GET /v1/threads/{id}` (with live status, pending approvals and questions, side branches, queued messages and the thread's model `usage`, and the latest task list), `DELETE /v1/threads/{id}` (`?destroy_machines=`, §14.12), `PATCH /v1/threads/{id}` (`{title?, access?}`: a title is one line of at most 200 characters, not blank; `access` as §14.6 says; 409 once archived), `POST /v1/threads/{id}/regenerate-title` (T3 Code's regenerate title, for editors: the first six messages on its current branch, yours and the agent's, 2,000 characters of each, go to the org's default model (`serving` without a model: the default account's first) in the dialect its account takes as it is, not streamed, its usage recorded as yours on the thread; the answer's first line, without quotes, a `Title:` label or a trailing period and cut at 80 characters, becomes the title as a rename by you; 422 without messages, 404 without an account, 502 when the call fails or answers nothing), `GET /v1/threads/defaults` (`{access}`, what a new thread gets; any signed-in person), `PATCH /v1/threads/{id}/state` (`{pinned?, pin_order?, active_order?, settled?, snoozed_until?, auto_settle?, seen?}`, what's left out staying as it is; `snoozed_until: null` wakes it, `seen: false` marks it unread; for viewers too, since it's only yours, §14.15; answers the `Thread`), `GET /v1/threads/search?project=&q=&limit=` (2 to 200 characters, matched ignoring case: the project's threads that aren't archived whose titles have them, newest first, then those with messages that do, yours or the agent's on the thread's current branch back through its forks, newest first; one match a thread, `{thread, title, entry, role, excerpt}`, the excerpt up to 40 characters before and 100 after on one line; it reads at most the newest 400 entries that might match, so it stays bounded), `/archive`, `/unarchive` (editors; the sidecar first, which makes it idle again, then `archived_at` cleared and a `thread.unarchived` event; 409 if it isn't archived), `/messages` and `/steer` (each with `attachments?`, `model?`, `effort?` and `fast?`, and `/messages` with `compact?`, §14.6), `/compact`, `DELETE /queue/{qid}`, `PATCH /queue/{qid}` and `POST /queue/{qid}/steer`, `/approvals/{aid}`, `/questions/{qid}` (§14.6), `/rollback`, `/fork` (`{at_entry?, title?, side_chat?, message?}`), `GET /v1/threads/{id}/side-chats` (§14.14), `/clear` and `/clear/undo` (§14.13), `/abort`, `/retry`, `/takeover`, `GET /v1/threads/{id}/entries?before=|after=&branch=` and `GET /v1/threads/{id}/events` (the sidecar's SSE stream, passed through). Each operation names its thread (or, to create and list, its project) as its `x-resource`, and the caller's project role there decides (§18.5): viewer to read, editor to steer, approve, answer questions, roll back, fork, start side chats, clear, rename, switch access modes, archive and delete, owner to add allow rules; the org's owners and admins count as project owners; a caller with no role in the project gets 403. Thread tokens can't call them. A rename and a change of access mode are events of their own (`thread.renamed`, `thread.access_changed`: the org, the project, `by`, the new value and `previous`), so the org's audit log shows them (§18.7). Rollback and fork bring the machines along (§14.7). **`anastroctl thread create --project <name-or-id> [--title] [--model] [--access] [<message>] | list | show [--branch] [--all] | rename <title> | access supervised|full | send | steer [--mode next-round|interrupt|queue] | wait [--status] [--timeout] | rollback | fork | side <question> | side-chats | clear [--undo] | approve [--deny] [--remember] | abort | retry | archive | unarchive | delete [--destroy-machines] | takeover | pin | unpin | settle | unsettle | snooze <duration> | wake`** (also `threads`; `pin` through `wake` set your own state, §14.15, `snooze 3h` until three hours from now): `show` prints the thread's state, its attached machines and its log, one line per message, tool call and result (`<entry> <kind> <text>`), which `rollback` and `fork` take entries from; `wait` waits until it's idle and fails if its run did. Not yet: `turns/{n}/diff`, `/v1/projects`, and answering questions from `anastroctl`.


### 15.6 Desktop app

A desktop app for macOS, Linux and Windows (`desktop/`, Tauri 2, `com.leftshift.anastro`) shows the cluster's web UI in a window, signed in as this device: it does in-process what `anastroctl ui` does (§15.1), so there is no link to open.

- **Reaching the cluster.** The app reads the client file (`~/.config/anastro/config.toml`, or `ANASTROCONFIG`), connects to the context's nodes over iroh with this device's key, and runs `anastroctl ui`'s proxy (`anastroctl_lib::ui::Proxy`) on loopback, port 7490 or the next free one, held for the app's life so the UI's origin, and what the UI keeps in local storage, stays the same across launches and clusters. The window signs itself in with the proxy's single-use link. A device that isn't signed in gets a page saying to run `anastroctl login`.
- **What the UI may call.** The cluster's UI is a remote origin to the app, so it may call only what a capability grants it: `notify`, `set_waiting` and `take_link`, nothing of Tauri's own. The window navigates only to the app's pages and the cluster's origin; other links open in the browser.
- **Notifications.** The UI's thread notices (finished, failed, approval or input needed) go to the system's notifications instead of the browser's, on by default, clicking one opening the thread. Closing the window hides it, so they keep coming; the webview isn't throttled in the background.
- **The count.** The threads waiting on you, as the tab title counts them, badge the Dock icon (macOS) and title the tray icon, whose menu opens the window, says who and where you are, switches between the client file's contexts (remembered across launches), reloads (signing the window in again after a sign-out) and quits.
- **Links.** `anastro://projects/<p>/threads/<t>` opens the app on that thread (one instance: a link goes to the running app); a thread's Copy ▸ Link copies one in the app.
- **Signing in.** A computer that isn't signed in (no client file, or a device key the cluster doesn't know) gets a start page that takes a sign-in link: Settings → Devices → Connect a device in a signed-in browser makes one (the phone's pairing link, §15.7), to open on this computer or paste. The app connects once with the link's pairing key, swaps in `anastroctl`'s device key, and adds the cluster to the client file (a context naming one of its nodes is kept; otherwise it's added under the link's name, made `current` if there's none), so `anastroctl` is signed in too. An opened link only proposes this, and the start page asks first: any web page can open one, and whoever made it would get this computer signed in to their cluster.
- **Building.** Its own Cargo workspace, so the main one (Nix, Bazel, `cargo clippy --workspace`) never needs GTK or WebKit. `just desktop` runs it, `just desktop web` with the UI from a local build (`ANASTRO_DESKTOP_UI`, only the API from the cluster), `just desktop-bundle` bundles it (`.app` and `.dmg`; `.deb` and AppImage on Linux, which needs WebKitGTK 4.1 and libayatana-appindicator). With `desktop/.env` (`desktop/.env.example`: a Developer ID's hash and an App Store Connect key) the macOS app is signed with hardened runtime and notarized, and the `.dmg` notarized and stapled too.

What's built so far: all of the above, run on macOS against the KVM dev cluster: a supervised thread started from the CLI raised "Approval needed" in the system's notifications and counted 1 on the Dock icon and in the menu bar, and clicking it opened the thread; signing in from an empty client file with a link from `anastroctl account device connect-phone` added the cluster and connected. The signed macOS app and disk image pass Gatekeeper as Notarized Developer ID. On Linux, `nix build .#desktop` (`nix/desktop.nix`) builds the app with a `.desktop` entry for `anastro://` links; the x86_64 build was run under Xvfb with a tray and notification daemon, signed in to the personal cluster, and a notification click opened its thread. Windows builds an unsigned x86_64 NSIS installer for the current user, registers `anastro://`, and uses the app's identifier for toast notifications, with body clicks opening the thread. On Windows, build from `desktop/` with `cargo tauri build --bundles nsis`; on Linux, `nix-shell nix/desktop-windows-shell.nix --run 'bash desktop/build-windows.sh'` supplies the pinned build tools and cross-compiles it with cargo-xwin. On a Windows 11 Enterprise 26H2 VM, installation, upgrade, sign-in, restarting with the saved identity, one-instance thread links, the waiting count, Quit and uninstall passed. Notification Center clicks opened the correct thread with the window hidden and after the app had quit; Windows uses `anastro://` protocol activation for these, since the live notification callback did not restore the app in that test. Four native Windows unit tests pass.

**Development against a deployed cluster.** `just dev [context]` serves the checkout's Vite UI and HMR socket through `anastroctl ui --dev-url`, after the proxy's same-origin and single-use sign-in checks; API routes keep using the enrolled device's iroh connection. `just dev-app [context]` uses the same proxy in a separate `Anastro Dev` app identity, with Tauri watching the desktop and shared client Rust code. `ANASTRO_DESKTOP_DEV_URL` selects Vite instead of a built UI; `ANASTRO_CONTEXT` selects the startup context.

For a checkout inside a machine, `just dev-machine <machine> [context] [checkout]` runs a companion on the signed-in computer and starts Vite in the guest, defaulting to `/workspace/anastro`. Its Browser tab opens the printed loopback URL. The companion carries the guest's API HTTP streams and WebSockets over the existing terminal connection, with acknowledged 16 KiB frames; the computer's authenticated proxy calls the cluster, and its device key and cookie stay there. The computer's forwarding server uses a private Unix socket, and the guest refuses foreign origins before forwarding HTTP or WebSockets. This preserves guest network isolation, including clusters whose nodes and relays have only private addresses. Stopping the companion closes Vite and API forwarding; a missing heartbeat closes the guest session after about 20 seconds. Tested against the personal cluster in a real machine, including HMR without a page reload, an API terminal WebSocket and shutdown with upgraded sockets. UI changes need no cluster deployment; API and sidecar changes still do. `anastroctl account device enroll <endpoint-id> --name <name>` also enrolls another computer's public key over an existing signed-in connection, without an HTTPS login endpoint.

### 15.7 iOS app

The desktop app's crate builds for iOS too (`desktop/gen/apple`, Tauri's Xcode project, the same `com.leftshift.anastro`): the cluster's web UI in its phone layout (below 768 px the sidebar is a drawer from a menu button in each top bar and the inspector a full-width sheet, inside the safe area), served on loopback by the same in-process proxy and signed in as the phone's own device over iroh.

- **Reaching the cluster.** As on a desktop, but the client file (`config.toml`) and the device key (`device.key`) are the app's own, in its data directory (`Library/Application Support/com.leftshift.anastro`). Nothing of the tray, single-instance or `notify-rust` is built for it.
- **Enrolling a phone.** It has no `anastroctl` to log in with, and a node refuses a key it hasn't enrolled before it answers anything (§11.4), so the phone can't ask over iroh. Instead Settings → Devices → Connect a device, on a signed-in device, makes an Ed25519 **pairing key** in the browser (WebCrypto) and enrolls it with `POST /v1/auth/devices` and `pairing: true` (a sensitive action, as approving a device is, and refused to API keys): one of your devices, named `Anastro app`, for ten minutes, whose principal (`pairing:<endpoint>`, `auth_method` `pairing_key`) may only call `whoami` and `POST /v1/auth/devices/replace`, on every API (the authorization middleware refuses the rest before any policy). The dialog shows a QR code of `anastro://enroll#<payload>`: base64url JSON of everything the app needs to connect, all in the fragment: the pairing key's seed, the cluster's name, and its control-plane nodes, each by its key, relay and direct addresses (`crates/anastroctl/src/phone.rs`). `anastroctl account device connect-phone` makes the same code from a terminal, as the CLI's context reaches the nodes, prints it as a QR code (or the link, with `--link`), and waits until the phone has swapped in its own key. The app opens on a welcome page until it's signed in: what Anastro is, the two steps, and **Scan code**, which shows the camera behind the page (`tauri-plugin-barcode-scanner`, windowed) around a frame and takes the code it reads; the Camera app opens the same link in the app too. Either way the app writes a client file with one context, named as the code says; makes its own key and keeps it in the Keychain (below); connects once with the pairing key to swap its own in (`replace` enrolls the new key by the old one's name, without an expiry, and revokes the pairing key, in one transaction); and connects as itself once the nodes admit it. A desktop app takes the same link (§15.6). A link opened on a phone that's already signed in only proposes the new cluster, for the start page to confirm, as on a desktop, since any web page can open one; a scanned code, or a link on a phone with no key yet, signs in at once. The nodes are the cluster's registered nodes, as the proxy the browser is behind reaches them when there is one (`anastroctl ui`, the desktop app: `GET /.anastroctl/nodes`, the client context it connects with, with each node's relay and direct addresses; workers in that context answer only an operator and are left out), else with each one's relay from the node's signed config (`iroh.control_plane_relays`). On the phone itself, the dialog's link opens the app directly. A cold launch's link comes in the scene's connection options, which tao ignores; `desktop/src/launch_url.rs` hands it on to tao's `scene:openURLContexts:`. `replace` also rotates any device key: the new one keeps the old one's expiry. An invite or recovery link (§18.3) opens the same way: the app redeems the link's key for its own (`anastroctl_lib::enroll`).
- **The phone's key.** In the Keychain, as a generic password readable after the first unlock since a restart (so the app can reconnect in the background) and only on this device (`kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`: never synced, backed up or migrated). The Secure Enclave holds only P-256 keys, and an iroh endpoint's key is Ed25519, used for every handshake; the Keychain's own encryption, under keys the Secure Enclave guards, is what protects it. The key is made on the phone and never leaves it: the QR code carries only the pairing key, spent within minutes. It waits under a second Keychain item until the cluster takes it, so a spent or expired code leaves the phone's working key alone.
- **Push.** First with the operator's own APNs key in the cluster's config, for whoever signs the app with their own team and bundle ID. The App Store app's key can't be every cluster's, so later a relay we run holds it, and clusters send it only a device token and a thread ID.
  - **The key.** `[push.apns]` names the team, the key's ID, the app's bundle ID, and the `.p8` key as a secret (`key = "secret:push/apns_key"`). `machined` gives them to `apid`, which signs APNs provider tokens with the key. Without them nothing is pushed.
  - **The phone.** Once connected, the app asks to show notifications, registers for remote ones, and sends its device token under its device key (`PUT /v1/auth/devices/push`, with whether APNs's sandbox issued it: the simulator, or a development provisioning profile). Revoking the device drops the token. `POST /v1/auth/devices/push/test` sends a test notification to each of the caller's phones and says what APNs made of it.
  - **What's pushed.** A trigger on `pi.threads` queues a thread's changes in `threads.push_outbox` when one of its people (its creator and who it acts as, while they can still see its project) has a phone: it waits on someone, failed, or finished, or stopped waiting. `apid` drains it, sending the notice the web UI would show ("Approval needed", "Input needed", "Thread failed", "Usage limit reached", "Thread completed") with the thread's title, a link to the thread, and as the badge the count of threads waiting in the projects they see. A change that isn't true by the time it's sent only updates the badge. A token APNs refuses is dropped; one from the other environment is moved there. One sent nowhere is tried again for an hour. Side chats and sub-agents push nothing.
  - **On the phone.** Settings → Notifications → This phone shows whether iOS lets the app notify and whether the cluster has its token (the app's `push_status`), turns them on (`push_enable`: asks, registers, sends the token), opens the app's page in iOS Settings once they've been refused (`app-settings:`), and sends a test; it rechecks when the app comes back to the front. Tapping a notification opens its thread, from a cold launch too. Notifications aren't shown while the app is in front, where the web UI tells you itself; the UI's count sets the badge while it's open.
- **Building.** `just ios` (`cargo tauri ios dev`; `just ios build`), with Xcode and a simulator runtime matching its SDK. `libc` is held at 0.2.186 in `desktop/Cargo.lock`: 0.2.190 made `in6_ifreq` macOS-only, and `netdev` (under iroh's `netwatch`) uses it on every Apple platform.

For UI development on a phone, a built web UI can be installed in `ui-override/` beside the app's `config.toml`. It survives normal app relaunches; removing that directory returns to the cluster's UI. `ANASTRO_DESKTOP_UI` takes precedence when set. API requests still use the phone's authenticated connection to the cluster.

What's built so far: the app in the iOS simulator against the dev cluster, enrolled by a link from `anastroctl ui` or `anastroctl account device connect-phone`, with the app running or not, and on an iPhone, signed with a development team. The web view fills the screen so sheets and backdrops paint behind the camera and home indicator; the page and sheet controls keep clear with CSS safe-area padding. The Xcode project's `Info.plist` carries the `anastro` URL scheme, the loopback ATS exception and the camera's usage description itself, as builds outside the Tauri CLI don't merge them. Push was checked in the simulator: registering, the permission prompt, a notification shown in the background, and a tap opening its thread warm and from a cold launch. Not yet: reconnecting after iOS suspends the app, enrolling a real phone (its cluster must reach it, and run this code).

---

## 16. Software architecture and testing

### 16.1 One Rust project

- **Everything in the control plane that we write in Rust is one Cargo workspace producing one multi-call binary, `anastrod`**, plus the `anastroctl` CLI. Each service in §2.1 is a role of that binary: `anastrod machined | apid | schedd | secretd | keyd | opd | relay | hostagent | dwfsd`. The same binary is built for macOS so `dwfsd` runs in Tart VMs and on operator Macs.
- Each role still runs as **its own systemd unit with its own sandboxing**. `secretd` and `keyd` have locked memory, no network except loopback and iroh, and nothing else in their address space, so one build and one version doesn't mean one blast radius.
- Shared crates: `config` (types → JSON Schema), `api` (axum handlers + utoipa, the source of the OpenAPI documents), `api-types` (shared request/response types, also used by generated clients), `db` (`sqlx` with compile-time-checked queries and migrations), `dwfs-control`, `scheduler`, `runs` (checkpoint links, rollback orchestration), `secrets`, `iroh-transport`, `telemetry` (OTLP exported directly; no collector process).
- **Two non-Rust parts we write**, both thin and separately tested: the web UI (`web/`, TypeScript) and the Pi Durable sidecar (`agents/`, TypeScript), because Pi Durable is TypeScript.
- **Third-party components we pin rather than write:** PostgreSQL, Patroni, etcd, WAL-G, cloudflared, Cloud Hypervisor, virtiofsd. These are battle-tested; replacing Patroni and etcd with Rust is an open question, not a goal.

### 16.2 Repository layout

```
anastro/
├── flake.nix
├── Cargo.toml                    # one workspace
├── crates/
│   ├── anastrod/                    # the multi-call binary: role dispatch only
│   ├── anastroctl/
│   ├── api/                      # axum routers + utoipa annotations
│   ├── api-types/                # shared types (server + generated Rust clients)
│   ├── api-client/               # generated from api/openapi/*.json at build time
│   ├── config/  db/  scheduler/  threads/  machines/  secrets/  iroh-transport/  telemetry/  inference/  auth/  integrations/ (github, onepassword)
│   ├── dwfs-control/             # catalog, leases, CAS, locations, GC, repack (keyless)
│   ├── dwfs-engine/              # prolly tree, blocks, packs, crypto, journal, replication
│   ├── dwfs-frontends/           # NFSv3 loopback server, FUSE
│   ├── keyd/  machined/  hostagent/  dwfsd/
│   └── sim/                      # deterministic simulation harness (§16.3)
├── agents/                       # Pi Durable sidecar (TypeScript, Node)
├── web/                          # Vite + React UI
├── desktop/                      # the desktop app (Tauri; its own Cargo workspace, §15.6)
├── api/openapi/                  # cluster.json, node.json, dwfs.json, agents.json (committed, CI-checked)
├── schema/                       # anastro.config.schema.json, anastro.node.schema.json (node files: same keys, none required)
├── nix/
│   ├── modules/                  # NixOS modules per role + Postgres HA, WAL-G, cloudflared
│   ├── image/                    # repart, UKI, verity, ISO/PXE/raw
│   └── tests/                    # NixOS VM tests (§16.3, §16.4)
└── docs/
```

The TOML schema is generated from the Rust config types and published as JSON Schema so editors (Taplo / Even Better TOML) give autocompletion and inline validation for `anastro.toml`, with a second schema for `nodes/<name>.toml`, which merge onto it and so require nothing. `.taplo.toml` maps each to its files. The landing site serves both at `https://anastro.dev/schema/<name>.json`, for config repos outside this one.

### 16.3 Testing

| Layer | Tooling | What it proves |
|---|---|---|
| Unit and property tests | `cargo test`, `proptest` | State machines (machine states, lease epochs, retention union, GC marking) hold their invariants for arbitrary inputs |
| Deterministic simulation | `crates/sim` on `madsim` or `turmoil`: `apid`, `schedd`, agents and fake hosts in one process with simulated network, clock and disk faults; every failure reproducible from a seed | Scheduling, failover, fencing, rollback and GC-after-restore never break the invariants below |
| Database | `sqlx` compile-time query checks; tests on real Postgres from Nix, one template database per test | Migrations, the CAS statement, link-table foreign keys |
| API contract | Committed-spec drift check; `oasdiff` against the last release; Schemathesis property-based fuzzing of a running `anastrod` against the spec | The spec is exactly what ships, and no change breaks clients by accident |
| Authorization | Cedar schema validation in CI; a policy test suite (allow and deny cases for every role × operation, generated from `x-roles` plus hand-written cases); every API test runs as several principals | No privilege escalation, deny-by-default holds, runs never exceed their acting-as user |
| Integrations | Recorded GitHub and 1Password API fixtures; a live nightly test against a sandbox GitHub org and a test vault (mint, push, PR, resolve, save, revoke) | Tokens are scoped to one repository and expire; revocation stops the next mint or resolve; agent saves never expose values |
| Sidecar | Vitest; a fake `anastrod` generated from the spec; crash-and-resume tests against real Postgres | Pi adapter correctness, idempotency keys, replay flags |
| UI | Vitest + Testing Library; Playwright end-to-end against a VM test cluster; visual snapshots | Threads, steering, approvals, rollback, diff and terminal flows |
| Guest | `just kvm-test`: the guest image under Cloud Hypervisor in a container with `/dev/kvm` (Colima's nested virtualization on a Mac), driven over hybrid vsock | The guest agent's exec, signals, terminals and sync work in a real microVM, with the workspace on virtiofs, and Nix builds in it |
| Machines end-to-end | `just kvm-e2e`: a converged node's and a worker-only node's real services (the node image's NixOS module and the Nix package) as a NixOS container under systemd in Docker with `/dev/kvm`, booting real machines under Cloud Hypervisor with DWFS workspaces, driven with `anastroctl` | A machine's life through the product: placement, `bash`, terminals, signals, isolation, adoption, spin-down, resume, moves between hosts, drains and destroy; its workspace's checkpoints, history, restore and forks; threads driving machines through a fake model: checkpoint links, steering, rollback, fork and restarts mid-command |
| Integration | NixOS VM tests: bootstrap, 3-node failover, upgrade and rollback, PITR restore with DWFS, converged node, thread rollback across a host move | The appliance behaves as specified |
| Live moves | NixOS VM test (nested KVM): a converged 3-node cluster running machines with a writer loop, an open terminal and a long `bash` call goes through `upgrade` from the previous release; then a drain with too little capacity, under `wait` and `stop` | No machine's processes restart, no write is lost, every pause stays under `max_pause`, the `bash` call completes once, the rollout waits or stops as configured |
| Online major upgrade | NixOS VM test: `postgres upgrade` under pgbench plus a live Anastro workload (threads running, runners checkpointing); forced aborts at each phase; rollback after cutover | No acknowledged write lost (linearizability check), write pause stays under `max_write_pause` or the cutover aborts cleanly, rollback loses nothing |
| Fault injection | Process kills, partitions, disk full, clock skew in VM tests; a Jepsen-style linearizability check of leases and head CAS | No acknowledged write is lost under faults |

What's built so far, of the machines' end-to-end lane (`nix/kvm-e2e`): `just kvm-e2e` builds `legacyPackages.<arch>-linux.kvmE2e.node`, a NixOS system of `nix/modules/anastro.nix` for the lane's nodes (`nix/kvm-e2e/repo`: `node1` with roles `controlplane` and `worker`, and `node2`, worker-only; single Postgres, no backups, DWFS on with the built-in key provider and an S3 workspaces store: RustFS from nixpkgs on `node1` at its lane address, `172.31.213.10:9000`, so `node2` reaches it too, with its STS, its bucket made before `machined` starts; `--local-store` points `filesystem.store` at a `local` store under `/var/lib/anastro-objects` instead, a Docker volume both nodes mount, as a shared filesystem would be), copies its closure into a Docker volume and boots its `init` in a privileged container per node, each with its own cgroup namespace, on a fixed Docker network (Colima: vmType vz with nested virtualization gives `/dev/kvm`); the system takes each node's name and seed from its container's hostname. It signs each node's config with the dev operator key; `machined` adopts it from `ANASTRO_CONFIG_SEED`, and `node1` starts sealed until `e2e.sh` runs `anastroctl cluster unseal` inside it with the lane's `secrets.age` (the DWFS keys and the workspaces store's root credentials, `storage/workspaces/*`, for the dev age identity); then `machined` starts Postgres, `apid`, `keyd`, `schedd`, `dwfsd` and the host agent as on a real node. `nix/kvm-e2e/test.sh` then drives it from inside `node1` with `anastroctl`, and stops at the first check that fails: the operator enrolls as the first admin and a second device logs in through the HTTPS API and is approved; the host registers, untainted; an org, a project and a machine with an `env`, which boots on the node; `bash` output, stderr, exit codes (0, 1, 3, 127), the machine's environment, architecture, CPUs and hostname; an idempotency key replayed rather than run again; a terminal; `machine signal` interrupting a running call (exit 130); egress through NAT while the node's private address and the bridge are unreachable; a restarted host agent adopting the VM without restarting Cloud Hypervisor; spin-down keeping the disk, resume and `bash` resuming a stopped machine with it; the host listing. Workspaces, end to end: the machine's branch is `dwfsd`'s FUSE mount on the host (leased, its keys unwrapped by `keyd`), shared by `virtiofsd` and mounted at `/workspace` in the guest, where `bash` runs; a restarted `dwfsd` (well under its 120 s stop timeout) seals what the guest wrote first, and the host agent restarts the machine on the new mount; what the guest writes there without a commit is in the head spin-down leaves (the mount gone from the host) and back after resume; committing calls report `fs_before` and `fs_after`, each the next one's `fs_before`, and the machine's head; the snapshots become Portable in the store (on S3, `dwfsd` reading with STS credentials and uploading through presigned PUTs, and nothing in the local directory; with `--local-store`, in directories `schedd`'s GC (user `anastro`) can delete from); `machine history` lists them newest first, the head marked; `machine restore` to an earlier `fs_id` moves the machine to a new branch with the old files back (the old branch's snapshots still in its history); a machine made `--from` a snapshot has that snapshot's files in a workspace of its own, which it changes without touching the first; `nix/kvm-e2e/test-fs.sh` then checks `anastroctl machine diff` (by path and as a unified diff), `fs cat` and `fs ls` on the running machine's host and, the machine stopped, under read-only leases that are released after, with the cached diff sealed on the host; a `.dwfs.toml`'s exclusion and `node_modules/` live in the guest but in no snapshot or diff; a boot runs a `[[rebuild]]` hook before the first command and starts a `[[service]]`, the next boot on the branch skips the hook (its lockfile unchanged), and a restore runs it again on the new branch's fresh local layer and restarts the service; and destroy takes both machines' units, disks and FUSE mounts away and releases their leases. Then GC (`nix/kvm-e2e/test-gc.sh`, with `[filesystem.gc] grace` and `delete_after` at 20 s): a machine commits a base, a snapshot pinned (a row in `dwfs.pins`: pins have no CLI yet) and one more; a second machine is made `--from` the base and commits twice; the first is destroyed and its branch retired. A pass asked for with `anastroctl cluster fs gc --now` tombstones every pack the last commit uploaded, which stay in the store; after `delete_after` the next deletes them, and that snapshot's object and row, while the base's, the pinned one's and the fork's stay. With the runner's state wiped (no mounts, `dwfsd` restarted), the fork resumes with its files read from the store, restores to its earlier snapshot, and a machine made `--from` the pinned snapshot has its files. Threads, end to end (`nix/kvm-e2e/test-threads.sh`, which `test.sh` runs after GC): the lane's config turns on `[pidurable]` and `[inference]` (the gateway's keys are in `secrets.age`), so `machined` runs the agents sidecar; its model is `fake-model.ts`, an OpenAI-compatible Chat Completions server on the node (Node) that answers from a script in the latest user message, one tool call (`<tool> <json>`) or `say <text>` a line, which the operator links as the org's `openai-api-key` account at `http://127.0.0.1:7480/v1` (the lane's `apid` allows plain-http base URLs). With `anastroctl thread`: a thread makes a machine (`machine_create`) and runs two committing `bash` calls in it; its log shows the calls and their results with `fs_after`, the machine is attached to it, made by it, and its head is the last `fs_after`; the thread's checkpoint links are those snapshots; every model call went through the gateway (`inference.usage` rows for the thread) to the fake model. A rollback to the first call's result restores the machine to its snapshot on a new branch and leaves the rest of the log a side branch. A `next_round` steer joins after the running call and replaces the rest of the script; an `interrupt` steer stops a running `sleep` (the call recorded `interrupted`, with a checkpoint), and the steered command sees only what the interrupted one wrote before it. Restarting `anastro-agents` mid-command (the call recorded interrupted, the task resumed with an interrupted result), restarting `anastro-apid` (which finishes the call before it stops; the model call made meanwhile retries) and killing it (started again, it marks the call interrupted, and the sidecar's retry gets that): each time the thread answers again and the command ran once (one `bash_runs` row, one line it appended). A fork at the first call's result gets a stopped copy of the machine at that snapshot, attached to the new thread, which starts when the fork's `bash` uses it, reads the old files, and changes them without touching the original. All of that runs while `node1` is the only host. Then the worker-only `node2`: it runs the host agent and `dwfsd` and nothing of the control plane, and hasn't registered (its seed names no endpoints); `anastroctl cluster apply` from a client file naming both nodes signs configs pinned to their endpoints, and `node2`'s host agent registers with `node1`'s `apid` over iroh, untainted, while `node1` now carries `controlplane:trusted-only`. A machine lands on `node2` and runs `bash` there; its workspace is `node2`'s `dwfsd`'s FUSE mount, granted and leased to `node2`'s host agent, and a committing call's snapshot becomes Portable in the store. A move waits, the machine running on `node2`, while the only other host is one it doesn't tolerate. A machine that tolerates it moves to `node1` gracefully (`machine move --graceful`): what it wrote on `node2`, committed or not, is in its workspace there, under `node1`'s grant and a lease with a higher epoch, its own disk stayed behind, and `node2` runs no VM, mount or disk of it. Then a process in it, in a process group of its own, counts five times a second into a file on its own disk and through a file it holds open on its workspace, and it live-moves to `node2` (`machine move`): the same boot ID, uptime on, the process alive and counting, its open file still written, a bash call streaming through the move ending with all of its output, once, its run ended on `node2` and its command run once, its own disk, address and MAC with it, egress from `node2`, the lease `node2`'s under a higher epoch, `node1` without its VM, mount or disk, and the pause under `max_pause` (210–280 ms in the lane: 65 of them the disk's last changes, 35 the seal and upload, 125 the target's mount and `virtiofsd`); then back to `node1` the same way, a terminal open through it, its output whole and once and the same shell after, and `hosts drain node1` live-moves it to `node2` again with what it wrote since, and a machine made while `node1` is cordoned lands on `node2`. `--dev` runs `anastrod` and `anastroctl` from `cargo zigbuild` (static musl) instead of the Nix package, so a change needs neither; `up`, `test` (once per `up`: the first checks want `node1` alone), `shell [-n node2]`, `down` and `clean` keep the nodes around between runs. On a container node, networkd can't finish without udev, so the lane turns off `systemd-networkd-wait-online` (Docker has configured `eth0` already). `just linux-test` runs the Linux-only unit tests (`cargo test`, by default `-p anastro-hostagent -p anastro-guest`) as root in a privileged Linux container, with the cargo home and target in a Docker volume; tests needing `DATABASE_URL` run on the Mac. Not yet: approvals in supervised threads, a repack in the lane (none of its packs is sparse enough, or a day old), and running it in CI (it needs KVM).

For trying the product by hand, `just kvm-cluster` (`nix/kvm-cluster`) boots the same container node (`legacyPackages.<arch>-linux.kvmE2e.cluster`) as three converged nodes, `cp1` to `cp3`, from `nix/kvm-cluster/repo`: Patroni and etcd across them, DWFS on RustFS on `cp1`, threads and inference on, so machines run as well as the database's failover, unlike the VM dev cluster's on a Mac, which have no `/dev/kvm`. It runs the `anastrod` and `anastroctl` it cross-builds and the web UI from `web/dist`, shared into the containers (`deploy` replaces them), unseals the nodes from inside `cp1`, and reaches them from the Mac through each node's relay, whose port it publishes, since Colima forwards TCP but not UDP. The Mac's device is the first admin (`just kvm-cluster ui`). Its nodes share Colima's kernel and so its one watchdog, so `machined` there renders Patroni's watchdog off (`ANASTRO_PATRONI_WATCHDOG=false`); everywhere else Patroni requires it. Each node fits one machine of the default size (4 GiB, a 20 GiB disk): `max_memory` is 4.5 GiB (three of them in Colima's 16), and `vm_disk` is a 64 GiB sparse file; one made smaller by an older system grows when the node boots, its filesystem too (`e2fsck`, `resize2fs`), before the host agent mounts it. A node's own config changes reach a running cluster with `anastroctl -C nix/kvm-cluster/repo cluster apply`, not `up`, which only seeds first configs.

**Invariants checked in simulation and VM tests:**
- never two RW leases on one branch with the same epoch;
- an acknowledged head CAS is never lost, including across failover;
- after a rollback, every machine attached to the thread has mounted the snapshot of its latest reachable checkpoint link;
- no pack referenced by a restorable catalog is ever deleted;
- a `bash` step is never executed twice for the same idempotency key;
- a drain never stops a running machine unless `on_no_capacity = "stop"` or `--allow-stop` says it may, and a live move never runs a machine on two hosts at once;
- a Postgres major upgrade never loses an acknowledged write, and never pauses writes past `max_write_pause` without aborting;
- secret values never appear in logs, events or traces (log-scrubbing test);
- no token issued before a principal's `revoked_before` is ever accepted, and a thread's permissions never exceed its acting-as user's;
- no git token or secret value is ever written into a workspace snapshot, Pi's log, or command output reaching the model (scrubbing test with known values in env, files and generated output).

A release ships only when all layers pass, along with the DWFS release gates.

### 16.4 Filesystem release gates and benchmarks

DWFS ships only when every gate passes on **NFS loopback, FUSE, and FUSE-over-virtiofs into an Anastro microVM**:

| Gate | Pass criteria |
| --- | --- |
| **SQLite torture** | WAL and rollback-journal modes; concurrent readers and writers; `kill -9` during transactions; checkpoints mid-transaction; restore on the other OS. `PRAGMA integrity_check` is clean every time and no committed transaction is lost. |
| **Postgres crash consistency** | pgbench under load, checkpoint, restore on the same OS and architecture. Recovery succeeds and `amcheck` is clean. |
| **Xcode** | A multi-target project builds, incremental rebuild and indexing work, xattrs and Finder tags round-trip, FSEvents-driven rebuilds trigger. |
| **git** | clone, status, gc, worktrees, rebase, and concurrent `git status` on a 100k-file repo with no corruption. |
| **pnpm** | Install with a hardlinked store, link counts correct, survives snapshot and restore. |
| **File watchers** | Vite, `tsc --watch` and jest watch react to edits (FSEvents on macOS, inotify on Linux and in guests). |
| **Names** | Case-collision export check, NFC/NFD collision rejection, NFD lookup of an NFC file. |
| **AppleDouble** | `xattr -w`, Finder tags and resource forks round-trip; no `._*` files visible on Linux. |
| **Fault injection** | Daemon killed mid-write, network cut mid-upload, lease stolen during upload (orphan created, no data loss), disk full, clock skew of ±5 min, microVM guest killed mid-checkpoint. |
| **Control-plane PITR** | Restore the catalog to *T* mid-workload: every snapshot retained at *T* mounts; post-*T* snapshots become Orphaned and `AdoptOrphan` restores them; GC after reindex deletes nothing still referenced. |
| **Pi Durable retention and rollback** | Compaction releases exactly the snapshots no reachable entry links to; a rollback mounts the right snapshot and can be undone; snapshots sealed during a Pi Durable outage longer than one GC cycle survive. |

**Benchmarks** (compared with native APFS or ext4): `git status` on 100k files (warm and cold), `pnpm install` on a large monorepo, `tsc -b` and an Xcode clean build, SQLite WAL insert throughput, checkpoint latency (p50/p99) with an idle tree, a 1 GB dirty tree and Postgres under pgbench, **microVM checkpoint latency including the guest `syncfs()`**, and time to resume on a new runner with and without prefetch hints. **Targets:** within 1.5× native for metadata-heavy workloads and 1.1× for warm-cache sequential I/O.

**Release-blocking benchmark: pack size.** The 12 MiB target / 16 MiB maximum is validated against real checkpoint frequencies (request counts, repack churn, resume time) before v1, and the default adjusted if needed.

**Tuning rule for microVMs:** keep guest `syncfs()` plus the host barrier, and add a write-through cache mode for database-heavy machines only if the checkpoint benchmark misses the §13.7 budget.

**First DWFS milestone:** an FSEvents-over-NFS-loopback proof of concept on macOS (Xcode and file watchers depend on it), before the rest of the Mac frontend. Whole-VM `sync(2)` in the checkpoint barrier is accepted, because each Tart VM is dedicated to Anastro machines.

## 17. Inference

Anastro brokers model access for everything that runs in it. Subscriptions and API keys are linked once, as **inference accounts**, and every control-plane node exposes a model API that authenticated Pi sessions use. Raw credentials never leave the control plane.

### 17.1 Inference accounts

Accounts are runtime state (created by interactive login), not config: rows in Postgres, with credentials in the secret store (§8), envelope-encrypted per org.

| Field | Example |
|---|---|
| `kind` | `codex-oauth` · `openai-api-key` · `anthropic-api-key` · `claude-code` · `antigravity` (now) · `bedrock` · `vertex` · `chatgpt-siwc` (when available) |
| `org` | The org it's linked to; every thread and machine in that org can use it. Org owners and admins link, re-authenticate and remove accounts; members choose among them in the model picker |
| `linked_by` | The user who linked it, shown for audit |
| `label` | "Frank's Pro" |
| `status` | `active` · `needs_reauth` · `limited` (until a reset time) · `not_eligible` · `revoked` |
| `plan`, `account_id`, `email` | From the ID token, shown in UI and CLI |
| `limits` | Last observed usage windows and reset times, when the provider reports them |
| `credential_version` | Bumped on every refresh (§17.3) |

**`codex-oauth`** links a ChatGPT plan the same way the Codex CLI does, which is also how CLIProxyAPI and the OpenCode Codex plugin do it:

- OAuth **device-code** login against `auth.openai.com`, the same flow as `codex login --device-auth`, using the Codex CLI's public OAuth client configuration (taken from the Apache-2.0 Codex source and pinned in the image, updated with releases). The user opens `auth.openai.com/codex/device` on any signed-in device and enters a one-time code; codes expire after 15 minutes and are single-use.
- **Prerequisite:** device-code authorization must be turned on in ChatGPT → Settings → Security (managed workspaces may need an admin to allow it). If it's off, the code is never redeemed, so Anastro explains the setting when a code times out.
- The token response gives an access token, a rotating refresh token and an ID token. The ChatGPT account ID and plan are read from the ID token's claims.
- Inference goes to the Codex backend's Responses endpoint, the one the Codex CLI calls, with the headers it sends (bearer token, account ID, session ID, originator). The backend requires `stream: true` and `store: false`, and supports only a subset of Responses parameters.

> **Status and caveats.** This path is unofficial. OpenAI tolerates it in practice and many tools use it, but it relies on a private backend that has changed without notice. Community tools using it describe it as personal-use only, not for reselling access or serving other people's workloads from one person's plan. Anastro links accounts at the org level, where threads live: in a personal org that is exactly personal use; in a shared org, everyone in the org draws on that plan, which is the organization's call to make. When "Sign in with ChatGPT" access arrives, `chatgpt-siwc` replaces it as a separate account kind with the same gateway behavior (OAuth with the `chatgpt.tokens.use.direct` scope, then the public Responses API), and threads move over by switching the account.

**`claude-code`** links a Claude subscription with a long-lived token from `claude setup-token`. Requests run through the official Agent SDK and its matching Claude Code executable on the node-local agents sidecar. Subscription credentials never go through the direct Anthropic API adapter. Each native query generates one model turn with Anastro's tools exposed over in-process MCP; Pi executes the proposals under its existing approvals and persists the results. Subsequent generations receive portable history, so recovery and forks do not depend on native session files. Native built-in tools, settings sources, hooks and ambient provider credentials are disabled. The token is sealed like other inference credentials and replaced through re-authentication when it expires. SDK usage draws from subscription limits, per [Anthropic's current guidance](https://support.claude.com/en/articles/15036540-use-the-claude-agent-sdk-with-your-claude-plan).

**`antigravity`** links a Google account's Antigravity plan through Antigravity's own agent, the official `agy acp` (pinned in `nix/agents.nix` to the SHA-512 Google's updater manifest names), as T3 Code runs it. Nothing calls Google with the credential directly. Sign-in is Antigravity's own: the node-local agents sidecar runs `agy acp --login` in a fresh profile and the user opens the Google link it prints (`inference.logins.verification_uri`). They paste back the code Antigravity's page shows, through `POST /v1/inference/logins/{id}/code` on any node. The row's `code` (migration 0116) carries it to the node holding the login, which clears it as it takes it; the code is useless without that process's PKCE verifier. The profile's sign-in file (`antigravity-acp/antigravity-oauth-token`) is sealed like other credentials, with the plan and email the agent reports. The sidecar runs one agent process per account per node, with a private profile (`GEMINI_HOME`; `SSH_CONNECTION` and `AGY_ACP_FORCE_FILE_STORAGE` keep the sign-in in that profile's file, not a shared OS keyring), no inherited environment, no auto-update, and `clientInfo` naming Anastro (1.5.1 or newer, which offers every model without an allowlisted client name). Its token file is written only when the sign-in changes, so the agent's own access-token renewals stand. A thread's own requests (`anastro-antigravity-session`) keep one native session, as the agent's own clients do. Anastro's tools reach it over loopback Streamable HTTP MCP. The agent asks before each call; Anastro's are allowed, and the call is held open and returned to Pi as a `tool_use`. Pi's `tool_result` in the next request answers the held call, so the agent carries on its own turn, and a new user message is the next `session/prompt`. The agent gives up on an MCP call after 3 minutes regardless of progress notifications, so a call held 150 s is answered with a deferral asking it to stop and wait. That turn's reply isn't streamed (its usage is added to the next), and Pi's result goes in as the next prompt. A request whose history no longer matches what the session has seen (fingerprints that ignore cache breakpoints and the agent's own text) gets a fresh session with Pi's history, as do edits, rollbacks, forks, compactions and other nodes. Side requests without tools get one-off sessions. The agent's built-in tools (files, commands, browser, subagents, schedules) and `fs/read_text_file` are refused: they would act on the sidecar's node. Each session runs in an empty directory with a system prompt that says so. Models are the agent's `model` options, each with the thinking levels its `<model>-<level>` variants offer, kept 10 minutes; effort sets `thought_level`. Upstream errors arrive as a chat message and `end_turn`. The session log's last step (`conversations/<id>.db`, step type 17), read as T3 Code reads it, gives quota and rate limits with their reset (`rate_limit_error` with `resets_in_seconds`), lost sign-ins and other errors. Unlike T3 Code, Anastro doesn't call Google's quota endpoints, which would mean presenting the IDE's user agent with the credential. Plan limits show only as `limited` when a request reaches them.

What's built so far: accounts of kind `codex-oauth`, `openai-api-key` and `anthropic-api-key`, in the `inference` schema (migration 0008): `inference.accounts` (the fields above; `account_id` is stored as `provider_account`, `linked_by` as a user), `inference.credentials`, `inference.logins` (device codes in progress), `inference.tokens` (personal tokens), `inference.revocations` and `inference.usage`. API-key accounts may name a `base_url`, for another OpenAI- or Anthropic-compatible API; it must be `https://` (`apid` sends the org's key and requests there from inside the cluster's network), and `apid --inference-allow-http` lifts that for development. Removing an account deletes its credentials and keeps the row, `revoked`, for the usage that names it. **Credentials aren't in the §8.2 secret store yet**, since it isn't built: each is sealed the same way, in `inference.credentials`, with a random data key (XChaCha20-Poly1305) wrapped by a per-org key derived (HKDF-SHA256 over the org ID) from the cluster's **`inference/kek`**, both bound to the account and credential version. `apid` gets `inference/kek` and `tokens/signing_key` (§17.4) as node secrets: `anastroctl cluster bundle init` generates them (32 random bytes each), `[inference] enabled = true` makes every control-plane node need them, and `machined` renders them into files only `apid` reads (`ANASTRO_INFERENCE_KEK_FILE`, `ANASTRO_TOKEN_KEY_FILE`). Without them the inference endpoints answer 503. `inference.account_kinds`, when set, limits the kinds orgs may link; `validate` rejects kinds that aren't built. Not yet: `bedrock`, `vertex`, `chatgpt-siwc`, `not_eligible` (nothing sets it), moving credentials into the secret store with the KEK, and rotating `inference/kek`.

### 17.2 Linking, re-authenticating and removing accounts

Linking is the same everywhere, because it uses a device code rather than a browser redirect:

| Path | How it works |
|---|---|
| **Web UI** | Org settings → Inference → **Add account → ChatGPT (Codex)** shows the link and a one-time code (and a QR code for phones). Once the code is approved on any device, the card turns active. |
| **CLI** | `anastroctl inference account add codex [--org acme]` prints the link and code and waits for approval; works the same on a laptop, a server or over SSH. |
| **Import** | `anastroctl inference account import codex ~/.codex/auth.json` imports an existing Codex CLI login. Because refresh tokens rotate, an imported login is **moved, not shared**: the local Codex CLI must log in again afterwards, or the first refresh on either side breaks the other. The CLI says so and offers to clear the local file. |

The control plane polls for approval, receives the tokens directly, and stores them; nothing is written to the user's disk.

Day to day:

```
anastroctl inference account list                    # accounts, status, plan, usage windows, last refresh
anastroctl inference account reauth <id>             # new device code; replaces credentials, keeps the account ID and the threads using it
anastroctl inference account test <id>               # tiny streamed request; checks token, plan and limits
anastroctl inference account default <id>           # default account for new threads in the org
anastroctl inference account delete <id>             # deletes credentials (and revokes them where the provider supports it)
anastroctl inference token create [--ttl 12h]       # personal gateway token for my own Pi sessions (§17.4)
anastroctl inference proxy                   # credentialed local OpenAI-compatible endpoint on 127.0.0.1, forwarded over iroh
```

In the UI, each account is a card with a status badge, plan, usage bars for the reported windows, last refresh, and **Re-authenticate** (prominent when `needs_reauth`), **Test**, **Set default** and **Remove**. Accounts that need attention also raise a banner on threads that use them.

What's built so far: the API (tag `inference`) and `anastroctl inference account list | add codex|openai|anthropic | import codex [<auth.json>] [--clear-local] | reauth | test | default | set [--label] [--budget] | remove | token | tokens | revoke-token | usage | proxy`. Members of an org see its accounts (`GET /v1/inference/accounts[?org=]`, `GET /v1/inference/accounts/{id}`); its owners and admins link (`POST /v1/inference/accounts`), re-authenticate (`POST …/{id}/reauth`), test (`POST …/{id}/test`), make default (`POST …/{id}/default`; an org's first account is its default), rename or budget (`PATCH …/{id}`) and remove (`DELETE …/{id}`) them. `org` is an ID or a name, defaulting to the caller's personal org, else their only one. API keys come from stdin or a prompt and link at once. `add codex` asks `auth.openai.com` for a device code (`/api/accounts/deviceauth/usercode`), answers 202 with the link (`<issuer>/codex/device`) and code, and the node that started it polls (`/api/accounts/deviceauth/token`, at the issuer's interval) until the code is entered, then redeems the authorization code with PKCE (`/oauth/token`, redirect `<issuer>/deviceauth/callback`) and links the account; the CLI polls `GET /v1/inference/logins/{id}` (`pending`, `linked`, `expired`, `failed`), and an expired login explains the ChatGPT security setting. A login whose node restarts reads `expired` once its 15 minutes are up. Re-authenticating a Codex account starts a new device code, or imports one, keeping the account's ID. Org roles are checked in the handlers against `auth.org_members` (the operations' `x-roles` say `authenticated`) until org-scoped Cedar resolution exists (§18.5). The device-code and token endpoints are from the Codex CLI's source, checked here only against a fake issuer. Linking and re-authenticating an account need a device key (§18.2). Not yet: the UI, QR codes, revoking Codex logins at OpenAI on removal (removing deletes them here only), and notifying owners beyond the `inference.account.*` events.

### 17.3 The gateway

Every control-plane node serves the gateway from `apid`, on the same router as the rest of the API (both transports, §5.3). Any node can serve any request.

```mermaid
flowchart LR
    PD["Pi Durable sidecar<br/>(threads)"] -->|"thread token"| GW
    LOC["Pi on your laptop<br/>via anastroctl inference proxy"] -->|"personal token, over iroh"| GW
    VM["Agents inside a machine<br/>(opt-in)"] -->|"machine-scoped token"| GW
    subgraph CP["Any control-plane node"]
      GW["apid gateway<br/>/v1/inference/*"]
      CRED["credential cache<br/>(per node, in memory)"]
    end
    GW --> CRED
    CRED -->|"refresh: one node at a time"| PG[("Postgres + secret store")]
    GW -->|"codex-oauth"| CX["Codex backend"]
    GW -->|"api keys"| API2["OpenAI / Anthropic / Bedrock / Vertex"]
```

**Endpoints** (in `api/openapi/cluster.json`, tagged `inference`):

```
POST /v1/inference/responses          # OpenAI Responses API (streaming); native shape for codex-oauth and OpenAI
POST /v1/inference/chat/completions   # OpenAI Chat Completions, translated per provider
POST /v1/inference/messages           # Anthropic Messages shape, for Claude via API key / Bedrock / Vertex
POST /v1/inference/anthropic/v1/messages  # the same, where Anthropic SDKs look (base URL …/v1/inference/anthropic)
GET  /v1/inference/models             # models available to the caller, per account
GET  /v1/inference/usage              # caller's usage per account, thread, machine and day
```

**Credentials and refresh**

- Each node keeps decrypted access tokens in memory only, keyed by `(account, credential_version)`.
- Refresh happens shortly before expiry, or after a 401, under a Postgres advisory lock **per account**, so only one node refreshes at a time. Refresh tokens rotate, so two concurrent refreshes would invalidate the account. The new access and refresh tokens and the bumped `credential_version` are saved in one transaction, and other nodes pick up the new version through the events doorbell (§6.7).
- A refresh rejected by the provider marks the account `needs_reauth`, fails its in-flight requests with a clear error, pauses threads using it, and notifies the owner (UI banner, event, optional push).

**Request handling for `codex-oauth`**

- Forces `stream: true` and `store: false`; strips unsupported parameters; maps `system` messages to `instructions`.
- Because `store: false` means no server-side conversation state, multi-turn context travels in the request, including encrypted reasoning items returned by the backend. Pi already sends full context each turn.
- A stream counts as successful only on `response.completed`; a stream cut off by a limit is reported as an error, never as a truncated answer.
- Chat Completions and Messages requests are translated to and from Responses events by the gateway, the way CLIProxyAPI does, so tools that only speak one dialect still work.

**Limits and failover**

- Usage windows reported by the backend (when present in response headers) update the account's `limits`. A limit error marks the account `limited` until its reset time and pauses threads using it with "limit reached, resets at 14:20".
- Optional per-thread fallback to a **paid** account (`openai-api-key`, `anthropic-api-key`, …) configured by the owner. The gateway never rotates across several subscription accounts to get around limits.
- Owners can set per-account budgets (requests or tokens per day) and per-thread budgets; exceeding one pauses the thread rather than failing it.

**Accounting.** Token usage from each `response.completed` is recorded per account, thread, machine, user and model, shown in the UI (thread header, account card, usage page) and exported as metrics.

What's built so far: the endpoints above, each forwarding to an account that takes its dialect as it is: Responses to `codex-oauth` (`<backend>/responses`) and `openai-api-key` (`<base>/responses`), Chat Completions to `openai-api-key`, Messages to `anthropic-api-key` (`<base>/v1/messages`). The account is the one named by the `anastro-account` header, else the token's first, else the org's default, else its oldest, of those that take the dialect; the response names it in `anastro-account`. With none that takes it, the `no_account` 404 says whether the org has no account linked (`the org has no inference accounts linked`) or has some that take other dialects (`none of the org's inference accounts takes … requests`), which the thread view tells apart. The caller's own `Authorization` and `x-api-key` never go upstream; `anthropic-version`, `anthropic-beta` and `openai-beta` do. Streams pass through untouched as they arrive, read on the way for usage and completion; a stream that ends before its last event (`response.completed`, `message_stop`, `[DONE]`) gets an `error` event in its own dialect appended. Streaming Chat Completions requests get `stream_options.include_usage`. A Codex request gets `stream: true`, `store: false`, the backend's supported parameters only, `system` input messages folded into `instructions` (and without any, a leading `developer` message, as Pi and OpenAI SDKs send a system prompt to reasoning models), `include: ["reasoning.encrypted_content"]`, and the Codex CLI's headers (`chatgpt-account-id`, `originator`, `session_id` = the thread, `OpenAI-Beta`); a caller that didn't ask to stream gets the stream collected into the final response. Credentials are cached per node by `(account, credential_version)`; each request reads the account row, so a version another node saved is picked up on the next request without the doorbell. A Codex access token is refreshed when it expires within 5 minutes, and once after a 401, in a transaction holding the account's advisory lock: if the version moved since it was read, the other node's tokens are used instead. A refused refresh, or a 401 from an API key, marks the account `needs_reauth`. A 429 marks it `limited` until `retry-after`, the error's `resets_in_seconds`, or the exhausted Codex window's reset (default 60 s), as does a limit error mid-stream; requests to a `limited` account are then refused before reaching the provider, and its next success makes it `active`. Refusals are problem+json with an `anastro-inference-error` header for the caller to act on (`needs_reauth` 403, `limited` and `budget` 429 with `retry-after`, `invalid_token` 401, `not_member` 403, `no_account` 404, `model_not_allowed` 403). Provider errors pass through with their status and body. The `x-ratelimit-*`, `anthropic-ratelimit-*` and `x-codex-*` headers of each response become the account's `limits`. `daily_token_budget` (tokens per UTC day, per account) refuses requests once spent. Every request writes an `inference.usage` row (account, user, principal, project, thread, machine, model, input, output and cached tokens, and `ok`, `error`, `cut_off` or `cancelled`); `GET /v1/inference/usage` returns the caller's, per day, account, thread, machine and model, and with `all=true` everyone's to an org owner or admin. **Effort and fast mode.** The gateway knows models from pinned data (`crates/inference/src/models.json`, matched by the longest prefix of the model's name): their context window, the efforts they take (Pi's levels, lowest first, `off` among them when thinking can be turned off), their default, whether thinking is only on or off, and whether they have a fast mode. A request's effort may come in its dialect's own form (`reasoning_effort`, `reasoning.effort`) or, on any endpoint, as a Chat Completions caller writes it (`reasoning_effort`, with `none` for `off`); its fast mode as `service_tier: "priority"` or `speed: "fast"`. For a model in the table the gateway writes them the way the provider takes them, an effort the model doesn't take becoming the nearest one it does (the next up, else the highest; `off` the lowest where thinking can't be off): Chat Completions gets `reasoning_effort` (`off` as `none`), Responses (OpenAI and Codex) `reasoning.effort`, and Claude `thinking: {type: "adaptive"}` with `output_config.effort` (4.6 and later; the request's own `thinking.display` kept), its `off` as `{type: "disabled"}` (`between_tools` for Sonnet 5.5), or, for older models, `thinking: {type: "enabled", budget_tokens}` (1,024 to 32,000 by level, `max_tokens` raised past it, `temperature` and `top_k` dropped). Fast mode is OpenAI's priority processing (`service_tier: "priority"`) or Claude's `speed: "fast"` where the model has one without a beta (Opus 5.5, Fable 5.2), and dropped elsewhere and on Codex accounts. Models the table doesn't know pass through untouched. `GET /v1/inference/models` gives each model its `capabilities` from the table (`context_window`, `efforts`, `default_effort`, `thinking_toggle`, `fast`), or, for a Codex model the table doesn't know, from what the backend lists for it (its context window, its reasoning levels that are Pi's, its default, never `fast`), which the composer offers. `GET /v1/threads/{id}` sums the thread's `inference.usage` rows in `usage` (requests, input, output and cached tokens; indexed by thread in migration 0024). `GET /v1/inference/models` lists each API account's own `/models`, and for a Codex account the models the backend offers it, as the Codex CLI asks for them: `GET <backend>/models?client_version=<version>` with the `/responses` headers (bearer token, `chatgpt-account-id`, `originator`, the configuration's headers), its access token refreshed first if it's about to expire. The version is pinned in `codex.json` (`client_version`, a current Codex CLI release), as the backend leaves out models newer than the client. Those with `visibility: "list"` are listed, in `priority` order, kept per account for 5 minutes since the model picker asks often; when the call fails or lists none, the pinned `models` are listed instead (not kept). `anastroctl inference account test` without a model tries a Codex account's first. Request bodies may be up to 64 MiB. The tests run every path against a fake provider and issuer: streaming and not, cut-offs, limits, budgets, the device-code login, refresh after a 401, a refused refresh, re-authentication by import, a Codex account's model list and its fallback, and two nodes refreshing a rotating login at once (one refresh). `just kvm-e2e` sends threads' model calls (streaming Chat Completions with tool calls, from Pi's provider) through the gateway to a fake OpenAI-compatible model linked as an `openai-api-key` account (§16.3). Not yet: translating between dialects (Chat Completions or Messages to a Codex account; threads call each model on its account's own dialect instead, §14.9), Codex fast mode (the Codex CLI now sends `service_tier: "priority"` for models whose listing offers it; the gateway still drops it), a context-window choice (every Claude model the table knows has its 1M window by default; Sonnet 4.5's beta isn't offered), fast mode for models that need a beta header, fallback to a paid account, per-thread budgets (only their usage is shown), pausing threads (the sidecar's, on `anastro-inference-error`), metrics, and Bedrock and Vertex.

### 17.4 How Pi sessions authenticate

The gateway never accepts provider credentials from callers. Callers present an Anastro **gateway token**: a short-lived, signed token bound to a principal, the accounts it may use, a model allowlist and budgets.

| Caller | Token | How it's delivered |
|---|---|---|
| Pi Durable sidecar, for a thread | **Thread token**: bound to the thread, its acting-as user and their chosen account(s); expires with the thread's lease, renewed with it | Passed to the sidecar when it claims the thread; Pi's provider is configured with `baseURL` = the local node's gateway and `apiKey` = the thread token |
| An agent the user runs **inside a machine** (opt-in per project) | **Machine token**: bound to the machine and its acting-as user (§18.6); revoked when the machine is destroyed, restored or reassigned | Injected as `OPENAI_BASE_URL` / `OPENAI_API_KEY` (and Anthropic equivalents) through the secret-injection path (§13.5), reaching the gateway via the host agent's iroh connection |
| You, running Pi on your own computer | **Personal token** (`anastroctl inference token create`) or the local proxy (`anastroctl inference proxy`) | The proxy listens on `127.0.0.1`, requires a fresh per-run credential written to a private file, and forwards over iroh with your operator identity, so no long-lived token is stored |

Tokens are checked against the `x-roles` and account ownership rules on every request (§5.3), and every request is attributed to a principal and thread or machine for usage and audit.

What's built so far, and the contract the sidecar codes against:

- **Endpoint:** the local node's `apid`, `http://127.0.0.1:7443/v1/inference` (its loopback listener; over iroh the same paths on `anastro/api/1`). Pi's OpenAI providers take that as `baseURL`; Anthropic SDKs take `http://127.0.0.1:7443/v1/inference/anthropic`.
- **Auth header:** `Authorization: Bearer <token>`, or `x-api-key: <token>` (a thread token too: the gate reads one from `x-api-key` when there's no bearer, as the sidecar's Messages calls send it). Anything that isn't a gateway token is refused (401), never forwarded. The gateway operations' `x-roles` are `public`: the gate lets them through and the gateway checks the token itself, since the gate knows only iroh identities so far. An enrolled device calling over iroh without a gateway token is the user it belongs to, in the org named by the `anastro-org` header (or their personal org): that's `anastroctl inference proxy`. Its loopback listener requires its own random, per-run bearer or API-key credential, exact `Host`, and either native-client traffic with no browser provenance or exact-origin Fetch Metadata. It refuses simple-content JSON submissions and cross-origin/PNA preflights, limits bodies and active streams, forwards only the gateway's paths, and strips the local credential and browser or forwarding headers.
- **Token format:** `agw1.<claims>.<signature>`: the claims are JSON, unpadded base64url; the signature is Ed25519 over `anastro-gateway-token/1\n<claims as encoded>`, by the cluster's `tokens/signing_key`, so every node verifies every token. Claims: `kind` (`thread`, `machine`, `personal`), `id`, `org`, `acting_as` (a user), `project`, `thread`, `machine` (as the kind has them), `accounts` (allowed, in order of preference; empty for any in the org), `models` (empty for any), `iat` and `exp` (Unix seconds).
- **Checked on every request:** signature and expiry; that `acting_as` is an enabled member of `org` and, when the token names a project, of that project (or an org owner or admin); that no subject it names (`user:`, `project:`, `thread:`, `machine:` + ID) has a `revoked_before` later than `iat` (`anastro_db::inference::revoke_before`, for whoever archives a thread, takes one over, or destroys, restores or reassigns a machine); for personal tokens, that it wasn't revoked.
- **Thread tokens** are minted in `apid` by `Inference::mint_thread_token(ThreadGrant { org, project, thread, acting_as, accounts, models, expires_at })` (in `AppState::inference`), with `expires_at` the end of the thread's lease, and minted again on each renewal. **Machine tokens** are below. **Personal tokens:** `POST /v1/inference/tokens` (`{org?, ttl_seconds?, accounts?, models?}`, at most `inference.token_ttl.personal_max`, default 24 h), shown once, listed (`GET`) and revoked (`DELETE /v1/inference/tokens/{id}`).

What's built so far, of **machine tokens**:

- **Opt-in.** A project lets its machines have one with `machine_tokens` (`auth.projects`, off by default): `GET`/`PATCH /v1/projects/{id}/inference` (`{machine_tokens, cluster_allows, can_edit}`; changing it is `project:owner`), `anastroctl project set --project <project> [--machine-tokens true|false]`, and a switch per project under Settings → Inference → Agents in machines. Without `inference.policy.allow_machine_tokens` it does nothing, which `cluster_allows` says.
- **Minting.** At each start of a machine (its first command after a boot, as for secrets, §19.6) the host agent asks `apid` for its token on `anastro/agent/1` (`POST /v1/agent/machines/{id}/inference-token`), answered only to the host agent of the host the machine is placed on. `apid` mints one (`Inference::mint_machine_token`) only with the cluster's policy and the project's opt-in, for a machine that's meant to run, whose acting-as user (the attached thread's, else its owner, §18.6) is a user, not a service account, and at least `editor` in the project; otherwise it answers why not, and the host agent asks again within 30 s. The token names the machine, its project, its thread if attached and the acting-as user, is issued at Postgres's clock after the machine's last revocation (a revocation in the same second makes the mint wait for the next, as `iat` is whole seconds), and lives an hour. It's read with the machine's row (and its thread's) locked `for share`, so a change being made to either commits first and is in the token or revokes it. The host agent asks again every 5 minutes and when the token is within 15 minutes of expiring.
- **Injection.** The host agent adds `OPENAI_BASE_URL` = `http://127.0.0.1:7446/v1/inference`, `OPENAI_API_KEY` = the token, `ANTHROPIC_BASE_URL` = `http://127.0.0.1:7446/v1/inference/anthropic` and `ANTHROPIC_API_KEY` = the token to the environment of every command and terminal it starts in the machine, under its secrets (a project secret by one of those names wins), and scrubs every token of the boot from their output as `[secret:machine-token]`. Like env secrets (§19.6) it's in no file in the machine, so in no workspace or snapshot; a new boot (resume, restore, a restart) starts without one and asks again.
- **The path to the gateway.** Machines can't reach the control plane over IP (§2.3). The guest agent listens on the guest's loopback, `127.0.0.1:7446`, and relays each connection as it is to the host's vsock port 1026 (`GATEWAY_PORT`), which Cloud Hypervisor hands to the Unix socket `vsock.sock_1026` beside the machine's own, so the socket names the machine (§19.3's pattern). The host agent serves HTTP/1.1 there and passes only the gateway's model endpoints (`POST` `responses`, `chat/completions`, `messages`, `anthropic/v1/messages`; `GET` `models`, `usage`, all under `/v1/inference/`, matched exactly) to `apid` on its own connection, as `/v1/agent/machines/{id}/inference/…`; anything else is a 404 from the host agent, and again from `apid`. The caller's token goes on as a bearer (from `Authorization` or `x-api-key`); hop-by-hop headers don't. A token of this boot that a long-running process started with is swapped for the current one, and one `apid` refuses (revoked when the machine was attached, say) is renewed and the request sent once more. Each request counts as the machine's activity for idle spin-down (§14.2).
- **Checked.** `apid`'s end takes only a machine token, and the gateway takes a machine token only from there, for the machine whose host agent forwarded it: a token taken out of a machine works nowhere else, not on `apid`'s listeners nor through another machine. Beyond every token's checks (above), on every request: the cluster's policy and the project's opt-in, both still on (so turning either off stops tokens at their next request), and the acting-as user still at least `editor`. Usage is recorded as `machine:<id>`, on the machine, its project and its thread if attached.
- **Revocation.** Triggers on `machines.machines` move `machine:<id>`'s `revoked_before` to the moment (`clock_timestamp()`) a machine stops being meant to run (spin-down, destroy), changes branch (restore, rollback), thread (attach, detach, reattach) or owner, and on `threads.threads` when an attached machine's thread is taken over; whatever path makes the change (the API, `schedd`, archiving) revokes. A user leaving the org or project is refused by the membership check.
- Tested in `crates/api/tests/machine_tokens.rs` (real Postgres, a fake OpenAI-compatible model): the opt-in and who may set it, minting only for the machine's host, the forwarded endpoints and nothing else, refusals outside the machine, through another machine and for a person's token, and revocation on spin-down (and a token minted in the same second after the resume working), attach, takeover, detach, losing edit access, the opt-in turned off, an owner change and destroy; the host agent's delivery, scrubbing, forwarding, path filter, swap and renewal with a stand-in `apid` and guest (`host_api` tests); the guest's relay over a socket; and in `just kvm-e2e`, from inside a real machine (§16.3).

Not yet, of machine tokens: an audit event per mint (usage records each request), per-project model or account allowlists for them, and budgets. Mac VMs use the SSH-forwarded gateway socket. Not yet otherwise: the thread API handing thread tokens to the sidecar (§14.9), `revoked_before` on users, projects and service accounts in the `auth` schema (`inference.revocations` holds it for now), and the gate itself accepting gateway tokens, as acting-as principals for the rest of the API.

### 17.5 Implementation

- One crate, `inference`, in the Rust workspace (§16.1): a `Provider` trait (login flow, refresh, request adaptation, stream translation, limit parsing) with one adapter per account kind. `codex-oauth` and `openai-api-key` ship first; Anthropic, Bedrock and Vertex adapters follow; `chatgpt-siwc` slots in when access arrives.
- The Codex client configuration (client ID, endpoints, headers, the Codex CLI version it presents, a fallback model list) is data pinned in the image, not code, so a backend change is fixed by an image release without code changes where possible.
- **Tests:** recorded-stream contract tests per adapter (including limit errors and mid-stream cut-offs), refresh-race tests in simulation (two nodes, rotating refresh tokens, crashes between refresh and save), translation round-trip property tests, and a nightly live smoke test against a real linked account (`anastroctl inference account test`).
- **Secrets hygiene:** tokens never appear in logs, traces or events; the log-scrubbing test (§16.3) covers gateway paths.

What's built so far: the crate is `crates/inference` (`anastro-inference`): sealing (`crypto`), gateway tokens (`token`), the Codex device-code login, refresh and pinned configuration (`codex`, `codex.json`, replaceable with `ANASTRO_CODEX_CONFIG`), an incremental SSE parser, and, instead of a `Provider` trait, one function per concern that matches on the account kind (`provider`: where a request goes and with which headers, how its body is adapted, how its response is metered and its limits read). Every kind's adapter ships at once, as there's no translation to share yet. The HTTP side is `crates/api/src/cluster/inference`, the queries `crates/db/src/inference.rs`. Credentials and tokens have redacting `Debug` impls and aren't logged; a test checks that no event payload and no stored ciphertext contains a linked key. Not yet: recorded streams from the real providers (the contract tests use a fake), the refresh race in simulation with crashes, translation property tests, the nightly live test, and the log-scrubbing test.

## 18. Users and authorization

### 18.1 Model

```mermaid
flowchart TB
    T["Org<br/>(personal or shared)"] --> U["Members"]
    T --> SA["Service accounts"]
    T --> P["Projects"]
    T --> INT["Integrations<br/>GitHub installations · 1Password connections · git identity"]
    U --> CR["Credentials<br/>device keys · API keys"]
    P --> M["Members<br/>user or service account + project role"]
    P --> TH["Threads"]
    P --> MA["Machines<br/>(attached to at most one thread)"]
    T --> IA["Inference accounts<br/>(linked per org)"]
```

| Entity | Notes |
|---|---|
| **Org** | The boundary for data, keys, storage prefixes and integrations (GitHub, 1Password, inference accounts). Every user gets a **personal org** they own when their account is created; more orgs are created by users and joined by invite. A user can belong to several orgs and switches between them in the UI (`anastroctl --org`) once they do (§18.8). |
| **User** | A person. Has a role in each org they belong to (owner of their personal org) and any number of credentials. Disabled users keep their history but can't authenticate. |
| **Credential** | Something that proves a user's identity: a device's iroh key, or an API key (§18.2). |
| **Service account** | A non-human principal for automation (CI, scheduled jobs). Owned by a project or the org; issues short-lived tokens only. |
| **Project** | The main sharing unit. Threads, machines, workspaces, quick actions and project secrets belong to a project; access comes from project membership. |
| **Inference account** | Linked to an org (§17) by an org owner or admin; usable by every thread and machine in that org. |

All of this lives in Postgres (`auth` schema), is covered by backups, and is managed through the API, CLI and UI.

What's built so far: orgs, their members (`owner`, `admin`, `member`, `viewer`), projects and their members (`owner`, `editor`, `viewer`), and service accounts, in `auth.orgs`, `auth.org_members`, `auth.projects`, `auth.project_members` and `auth.service_accounts`. Org, project and service-account names are 1–40 lowercase letters, digits and inner dashes, and never a UUID, since paths take an org by ID or name; projects are named within their org. A project member must be a member of its org, and leaving an org (or being removed) leaves its projects. A service account belongs to an org, with an org role, or to one project, with a project role: an org's service account has no role in projects it doesn't administer, and there's no adding one to other projects yet. Users have an optional `email` (unique, case-insensitive), the one they were invited at. Credentials are device keys and API tokens (§18.2). Not yet: user disabling.

### 18.2 Authentication

People authenticate with **device keys** only. Browsers never sign in on their own: the web UI is opened through a device, by `anastroctl ui` or the desktop and phone apps, whose local proxy forwards every request over iroh as that device (§15.1). There are no web sessions, passwords, passkeys, OIDC or Cloudflare Access sign-ins.

| Method | Used by | How |
|---|---|---|
| **Device keys** (iroh) | `anastroctl`, `anastroctl ui` and the apps, MCP clients through `anastroctl mcp serve`, `inference proxy` | Each device has its own key, generated locally (OS keychain, Secure Enclave or YubiKey; hardware-backed keys are recommended for cluster admins, and the UI flags admin devices without them) and approved once (§18.3). Iroh authenticates the key on every connection. |
| **API keys** | Scripts, CI | Personal or service-account Ed25519 keys, made by the client; only the public key is registered. Scoped to projects and operations, with an expiry. |

Machine principals are separate and never map to users: control-plane nodes, host agents and runners authenticate with their enrolled iroh keys (§5.1) and get only the roles their job needs (`node`, `agent`, `runner`).

**Sensitive actions** (revealing a secret, approving a device, adding an admin, linking an inference account, deleting a project, inviting, issuing recovery links) need a device key, which proves itself on every request. An API key, or a tool call through `/mcp` (`auth_method` `mcp`), is refused with a plain 403: nothing turns it around, so there's no step-up prompt. Every Cedar decision has the credential as context (`auth_method`: `device_key`, `api_token`, `mcp`, or another principal's credential).

**Anastro's MCP server** (not to be confused with connectors, §19.9, the MCP servers Anastro uses) is `POST /mcp`, JSON-RPC, served only to a device's iroh connection: no bearer token, cookie or web page (a request with an `Origin` is refused, so a page can't use the local UI proxy's device identity). `anastroctl mcp serve` is the bridge an MCP client launches: newline-delimited JSON-RPC on stdin and stdout, each message posted to `/mcp` as the device, requests side by side. The desktop app's binary takes the same command (`anastro mcp serve`), as the app's device. The tools are the operations marked `x-mcp` (project, thread and machine operations), each call re-entering the API router with the device as the caller, so the gate checks roles, the resource, Cedar and audit every time. A tool call is never a sensitive action's credential, and like an API key it makes no credentials. Remote MCP over HTTPS, with Anastro as the OAuth authorization server, was removed for now (migration 0093 drops its tables and tokens) and is planned to return as an option (§21).

**API keys** (§18.4) are for scripts and CI. A key is an Ed25519 key pair its client makes; the cluster stores only the public key, its endpoint ID, so it holds nothing that works. `auth.api_keys` (migration 0097, which replaced `auth.api_tokens` and dropped the old bearer tokens) keeps the endpoint ID with the key's name, owner (a user or a service account), `projects` (none: wherever the owner reaches), `scopes` (operation IDs, or `read` for every `GET` but a WebSocket upgrade, which a terminal is; none: every operation), expiry (a minute to `[auth] api_key_max_ttl`, 90 days by default) and last use. A public key that is already a device, node, host, link or key is refused (409). A live key is in the enrolled set (§11.4), as `Identity::ApiKey`, so relays and nodes admit it and it reaches the cluster over iroh like a device, proving itself on every connection; `machined` gives it no node API role. The gate takes one as its owner, with `device` `key:<endpoint ID>`, credential `api_key` and `key` in audit records, and narrows it: an operation outside its scopes is refused, as is one without a resource when it has projects; a resource outside its projects gives it no roles, so neither do `auth::resource::require` and `visible_projects`; a project-scoped key holds no cluster role. Expired, revoked, its user disabled, or its service account disabled or revoked since (`revoked_before`), it leaves the enrolled set at the next publish and is nobody. A hand-written rule keeps it from making credentials: keys and devices. `POST`/`GET /v1/auth/keys`, `DELETE /v1/auth/keys/{id}` (`anastroctl account key create [--name] [--project]… [--scope]… --ttl 30d [--public-key <id>] [--out <file>] | list | revoke <id>`, Settings → API keys, which makes the key pair in the browser) are yours; `…/service-accounts/{id}/api-keys` (`key … --service-account <name> [--sa-project <p>]`, by who manages it) a service account's, within what it reaches, which it can't make itself. The secret is shown once as `anastro_sk_<seed in base32>`, a prefix secret scanners can match. `anastroctl` acts as a key given in `ANASTRO_KEY` or `--key-file` instead of the device key. In CI, commit the client file (§5.5), which holds no secret, and keep only `ANASTRO_KEY` in the CI's secrets; exchanging GitHub Actions' OIDC token for a short-lived key is deferred (§21).

**The local UI proxy** authenticates upstream as the enrolled device, removes every browser `Cookie` and `Authorization` header, and removes every upstream `Set-Cookie`, so nothing a browser holds reaches the cluster and the cluster sets no cookie on the browser's origin. The proxy's own session cookie stays with it (§15.1). `apid` takes no cookies at all. `machined` renders `[auth]` and the recovery key's public half for `apid` (`/run/anastro/apid/auth.json`, `ANASTRO_AUTH_CONFIG`). Migration 0096 dropped the browser sign-in tables (web sessions, web logins, passkeys, WebAuthn challenges, OIDC). API keys are tested in `crates/api/tests/api_keys.rs` and in the UI (`web/e2e/keys.spec.ts`).

### 18.3 Bootstrap, invites and new devices

Nothing reaches the cluster before it knows the key it comes from. A new device is approved by its key, and an invite or recovery link is itself a key, which nodes and relays admit only to redeem itself. There is no public login endpoint, no short code to intercept, and nothing over HTTPS.

- **First admin.** The operator who runs `anastroctl cluster bootstrap` becomes the first user, with `cluster:admin` and a personal org they own; their device key is the first credential. `bootstrap` names the device it runs on through every control-plane node's node API (`PUT /v1/bootstrap-admin`, `cluster:admin`, so the operator key), which writes its endpoint ID to `/var/lib/anastro-bootstrap/admin`, as root on the node can (an installed node has no shell); `apid` makes it the first admin while the cluster has no users and ignores the file afterwards. Running `anastroctl ui` on that device opens the web UI already signed in (the local proxy forwards with the device identity).
- **New devices, by their key.** `anastroctl login` prints the device's join string, `anastro-device:<endpoint ID>?name=<hostname>`, and waits. Someone signed in approves exactly that key as one of their own devices: `anastroctl account device approve '<join string>'` (or a bare endpoint ID; `--name`, `--expires-in-days`), or Settings → Devices → Approve (paste). It's `POST /v1/auth/devices` (`enroll_device`, a sensitive action, §18.2). The new device is admitted within a poll or two (§11.4), records what it is (`PUT /v1/auth/devices/info`) and is signed in. The approver names the key, so nobody in between can swap in theirs; both sides show the name and the short endpoint ID. A key that is already a device, a node or a link's can't be approved; a revoked device makes a new key. `login` needs a client file naming the cluster's nodes; a device without one signs in with a link instead.
- **Links.** `anastro://enroll#<payload>` (§15.7's format: a key's Ed25519 seed, the cluster's name and its control-plane nodes with their relays and direct addresses, base64url JSON, all in the fragment, which no link handler sends anywhere). The client that issues one makes the key and sends the cluster only the public half; the cluster never sees the secret. Whoever holds the link reaches the nodes as that key and spends it on the key of the device they're on, so the link's key never becomes a device:
  - a **sign-in link** for a new device of your own (`anastroctl account device link`, `account device connect-phone`, Settings → Devices → Connect a phone) is a pairing key: a device of yours for ten minutes that only replaces itself (`POST /v1/auth/devices/replace`);
  - an **invite** or **recovery link** is an enrollment key (`auth.enrollments.endpoint_id`): while it's live, `apid` publishes it with the enrolled set (§11.4), so relays and nodes admit it, and the gate lets it call only `whoami`, which says what it's for (`kind: "enrollment"`: purpose, org, role, project, email or the user being recovered), and `POST /v1/auth/enrollments/redeem` (`{endpoint_id, name, info, user_name}`), which enrolls the given key as its user's device and spends the link in one transaction. Once used or expired it's out of the set, and nobody.
  - `anastroctl login --enroll '<link>'`, the desktop app and the phone app redeem all three the same way (`anastroctl_lib::enroll`), then add the link's cluster to the client file and connect as the device.
- **Invites.** `anastroctl org invite create alice@example.com --role member --project api` or Settings → Members → Invite makes a single-use invite link, for 7 days. An org admin invites an email (lowercased; not one a user has) to a shared org as `admin`, `member` or `viewer`, and optionally to one of its projects (`editor` by default): `POST /v1/orgs/{org}/invites` with the link key's `endpoint_id`; its answer names the nodes for the link. `GET` lists the pending ones, `DELETE …/{id}` withdraws one (`anastroctl org invite list | delete <id>`). Only owners invite owners. Redeeming makes the user (with the ID the invite reserved, the `user_name` given or else the email, the email, a personal org), adds them to its org and project, and enrolls their device.
- **Account recovery.** A user who has lost every device is recovered with a single-use **recovery link**, for 24 hours, issued by a cluster admin only (`POST /v1/users/{user}/recovery-links` with the link key's `endpoint_id`, `anastroctl org member recover <user>`); still the issuer's to give when it's used (they must still be a cluster admin). Redeeming adds a device to the user, leaving their others. Invites and recovery links are sensitive actions (§18.2). Self-service recovery codes are deferred (§21).
- **`anastroctl cluster recover [--secrets secrets.age] [--user <admin>] [--name]`** is for a cluster admin (the first, by default) who has lost every device and has nobody to ask. It reaches the cluster over iroh **as the bundle's `auth/recovery_key`** (an Ed25519 seed `secret init` makes), which `machined` renders as `/run/anastro/recovery-key` from the node's `auth/recovery_public_key`, and its endpoint and the relay admit beside the enrolled set; the gate lets that key call only `whoami` and `POST /v1/auth/recovery`. The request is also signed with the key, over `anastro-recovery/2\n` and claims `{user, nonce, issued_at, device: {endpoint_id, name}}`, within five minutes of now and once per nonce (kept as a used `auth.enrollments` row), and enrolls `device`, the key of the machine running the command, for that admin (`user.recovered`, `via: operator_bundle`). It works from any machine with the bundle, an identity that decrypts it and a client file naming the nodes; no node holds the private half.

What's built so far: all of the above (migration 0095 drops the old public device logins and the token links, `auth.device_logins` and pending `auth.enrollments` rows). Every user gets their personal org in the transaction that creates them (`create_user`, which the bootstrap admin and invites go through), named after them as a slug (`Frank Chiarulli` → `frank-chiarulli`), or with a suffix of their ID when a shared org has the name. Migration 0004 gives users from before it theirs. Browsers open as the device with `anastroctl ui` or the apps (§15.1).

### 18.4 Tokens Anastro issues

Every token Anastro issues is short-lived, signed, bound to a principal, and narrower than the principal it came from.

| Token | Bound to | Lifetime | Revoked by |
|---|---|---|---|
| API key (a registered public key, not a token) | User or service account, scopes | Expiry required (max set by policy) | Key revoke, owner removal, service account `revoke-keys` |
| Thread token (inference, §17.4) | Thread, acting-as user, account | Thread lease | Thread archive, membership change |
| Machine token (§17.4) | Machine, acting-as user | Until spin-down or detach | Machine destroy, restore, detach or reattach, membership change |
| Personal inference token | User, org, account | ≤ `personal_max` | Token revoke, leaving the org |
| Git credential (GitHub installation token, §19.3) | Machine, acting-as user, one repository, read or write | ≤ 1 h | Expiry; minting refused once access is revoked |
| Lease token (DWFS, §13.10) | Runner, branch, epoch | Lease | Expiry, fencing |

Tokens carry an issued-at time; each user, project and service account has a `revoked_before` timestamp, and any token issued before it is rejected. That makes "remove from project" or "disable user" take effect on the next request everywhere, without tracking individual tokens.

What's built so far: service accounts act only with API keys (§18.2); their short-lived bearer tokens are gone (migration 0097). `POST /v1/service-accounts/{id}/revoke-keys` sets the account's `revoked_before`, so every key it was given until then stops working; deleting it deletes its keys. A service account can't make itself keys (a hand-written Cedar rule, §18.5). Not yet: signed tokens and the key they need (§8.6), and the other tokens in the table. Git credentials are built (§19.3): GitHub installation tokens, one repository each, at most an hour, minted only for the host agent running the machine.

What's built so far: the three inference tokens, as gateway tokens (§17.4): Ed25519-signed with `tokens/signing_key`, carrying `iat`, and checked against `inference.revocations` (`subject` → `revoked_before`), org and project membership and, for personal tokens, their row in `inference.tokens`. Machine tokens live an hour and are renewed by the host agent while the machine runs; spin-down, destroy, restore, attach, detach, a new owner and a takeover of its thread revoke them (`machine:<id>`, set by triggers), as does the acting-as user losing edit access or leaving, at the next request (§17.4). Not yet: the other tokens in the table, and `revoked_before` kept with users, projects and service accounts themselves.

### 18.5 Authorization

Every request goes through one decision function in `apid` and `machined`, on both transports:

1. **Authenticate** the caller to a principal (user, service account or machine principal), plus an **acting-as** user when the caller is a thread or machine token (§18.6).
2. **Resolve the resource** from the path (`/v1/machines/{id}` → machine → project → org).
3. **Decide** with Cedar, using the principal, action, resource and context.

**Roles**

| Scope | Role | Can |
|---|---|---|
| Cluster | `cluster:admin` | Everything on nodes, storage, upgrades, backups, cluster config; manage orgs; reveal cluster secrets |
| | `cluster:operator` | Node operations, upgrades, health, logs; no secret reveal, no org data |
| | `cluster:viewer` | Read-only health, metrics and config (secret refs only) |
| Org | `owner` | Everything in the org, including billing-level settings and auth configuration |
| | `admin` | Manage users, service accounts, projects, org secrets; disable (not use) inference accounts |
| | `member` | Create projects; access projects they're a member of |
| | `viewer` | Read projects they're a member of |
| Project | `owner` | Manage members, settings, secrets, quick actions; delete the project |
| | `editor` | Create and steer threads, approve actions, roll back and fork, use terminals, commit and open PRs |
| | `viewer` | Read threads, diffs, logs and files; no steering, terminals or approvals |

**Policies.** Each OpenAPI operation's `x-roles` (§5.3) states the minimum role at the resource's scope; at build time these compile into Cedar policies, so there is one engine and the spec stays the source of truth. Hand-written Cedar policies add the rules roles can't express, for example:

```cedar
// Inference accounts are usable only inside the org they're linked to.
forbid (principal, action == Action::"inference.use", resource is InferenceAccount)
unless { context.org == resource.org };

// Agents can't approve their own actions.
forbid (principal is Thread, action == Action::"thread.approve", resource);

// Revealing a secret needs a device key.
forbid (principal, action == Action::"secret.reveal", resource)
unless { context.auth_method == "device_key" };
```

- Entities (users, memberships, projects, ownership) come from Postgres; decisions are cached per request, and membership changes invalidate caches through the events doorbell (§6.7).
- Policies live in the repository, are validated against a Cedar schema in CI, and have their own test suite (§16.3).
- **Deny by default**: an operation with no `x-roles` fails the build.

What's built so far: the decision function is the gate in front of every operation (`crates/api/src/auth`), on both transports. It authenticates the caller: a service-account bearer token, else the iroh peer (a device, a node, or an operator key: on the node API an admin, on the cluster API only for its health and for draining nodes and rebalancing after a rollout, §4.4). For an operation with `x-resource` (§5.3) it reads the resource's ID from the path, query or JSON body, resolves it to its org and project (`auth::resource::resolve`: orgs, projects and service accounts, and machines and threads through `machines.machines` and `threads.threads`, which must have `id` and `project_id` columns), and finds the caller's roles there (`auth::resource::access`): no such resource is a 404, before any decision. Cedar then decides. Cluster roles are `Role` entities the principal is in. Org and project roles are `Group` entities built for the request (`org:<id>:admin`, `project:<id>:editor`), each in the next lesser role's, with the org's `admin` group in its projects' `owner` group: **org owners and admins act as owners of every project in their org**, without being its members. The resource names its groups in attributes, so `x-roles = ["project:editor"]` compiles to `permit (principal, action == Action::"…", resource) when { resource has project_editor && principal in resource.project_editor };`. Handlers find the `Resource` and `Access` in their request extensions; one that touches a second resource checks it with `auth::resource::require(db, principal, kind, id, role)`, and list endpoints filter with `auth::resource::visible_projects`. Hand-written rules are in `crates/api/src/auth/cluster.rules.cedar`, appended to the generated `api/policies/cluster.cedar` and validated with it. Machines' and threads' operations (§14.4, §15.5) declare project roles on their machine, thread or project this way; their handlers keep no checks of their own but for a second resource (the thread a machine is attached to). **Thread principals**: `thread` in an operation's `x-roles` next to project roles admits thread tokens on the same terms, as their acting-as user (§18.6): the resolver gives a thread its acting-as user's project role (`owner` for the org's owners and admins) in its own project only, and no org role, so `x-roles: ["project:editor", "thread"]` compiles to a permit for users and service accounts and one for `principal is Thread`, both `principal in resource.project_editor`; an operation that doesn't list `thread` admits none. With no `x-resource`, `thread` admits any thread and the handler decides (listing machines: the thread's own project). The policy tests decide every operation as every kind of principal, threads included, holding every combination of roles at its resource. Decisions have the caller's auth method as context (§18.2): hand-written rules require a device key for sensitive actions and keep API keys and MCP tool calls from making credentials (`Policies::decide_as`). Not yet: machine principals, and caching decisions or invalidating them through the doorbell; `machined` doesn't resolve resources (the node API has no scoped operations).

### 18.6 Agents act on someone's behalf

- A thread acts **as the user who started it**, and its tokens carry that user as `acting_as`. A machine acts as the acting-as user of the thread it's attached to, or as its owner when unattached; that decides whose project access, git permissions and secrets it can use; inference accounts come from the org (§17.1). Neither can do more than that user can, and is narrowed further: it can't reveal secrets, change membership, link inference accounts, or call cluster or org admin operations.
- If the user loses access to the project, their running threads pause and their thread and machine tokens stop working (`revoked_before`).
- **Approvals** in supervised mode need a human with at least `editor` on the project, never the thread's agent itself. Per-project "always allow" rules are themselves project settings, so only project owners can change them.
- Another editor can take over a thread (`POST /v1/threads/{id}/takeover`); from then on the thread, and the machines attached to it, act as them.

What's built so far: a thread token authenticates as `Principal::Thread` (thread, project, acting-as user), on every transport, while the thread isn't archived and its acting-as user is enabled and still at least `editor` on the project; otherwise it's anonymous. It is a principal of its own in Cedar (`Thread in Role::"thread"`), so it reaches only operations whose `x-roles` list `thread`, and none of the user operations (`authenticated` means `principal is User`): it can't approve its own actions, manage devices or call admin operations. A takeover sets the thread's `acting_as` to the caller and revokes its tokens; archiving revokes them too. Audit records carry `acting_as` for thread principals. A thread reaches the machine operations its tools call (§14.4), acting as its user in its own project, on machines attached to it; and the inference gateway, where a thread token is the thread's own caller: the org of its project, its acting-as user, usage recorded on the thread and project, refused once a `revoked_before` on the user, project or thread postdates the token or the user leaves the org. Machine tokens act as the machine's acting-as user (the attached thread's, else its owner) in the gateway only, and only while that user is at least `editor` (§17.4); a machine owned by a service account gets none. Not yet: `revoked_before` outside the gateway, machine principals in the gate. Membership removal, downgrade below editor and disabling a user now durably fence their threads and revoke tokens in the same transaction. The sidecar aborts foreground and background work at its next recovery pass and fences recovered tasks before scheduling them. It reports the pause reason; restoring membership does not resume work or revive old tokens. An editor must take over the thread.

What's built so far: gateway tokens carry their acting-as user (§17.4), and the gateway refuses them once that user is disabled, leaves the org or the token's project, or a `revoked_before` on the user, project, thread or machine postdates them. Inference accounts come from the token's org, never the user's. Not yet: everything else here, which needs the thread and machine APIs and acting-as principals in the gate.

### 18.7 Audit

Every authenticated mutating request, and every denied request from an authenticated principal, writes an event (§6.7): principal, acting-as, credential type, action, resource, decision and request ID. Anonymous denials are logged but not stored, so unauthenticated traffic can't turn into database writes. Secret reveals, role changes, device approvals, inference-account links and token creation are always recorded. Ops → Audit filters by user, project, action and decision, and audit events are exported with the rest of telemetry.

What's built so far: `audit.request` events (subject the principal) carrying the operation, decision, response status, credential type (`device_key`, `pairing_key`, `api_key`, `mcp` for a tool call, `thread_token`, `agents_socket`, `node_key`, `operator_key`, …), the API key's ID, device, resource (`project:<id>`), its org and project, a request ID (the caller's `x-request-id`, else a new one, echoed in the response), and who it was on behalf of: `acting_as`, the user a thread token or the agents sidecar acted for (the sidecar's, looked up from the thread its path names), with `thread`; and for a model's tool call through `/mcp`, the device's user with `via: "mcp"`. Connector calls are `mcp.tool_called` events with the same `acting_as` and `thread`, and are in the audit list. Machine tokens only reach the inference gateway, whose usage records already name the acting-as user, machine and thread, so model requests get no audit record of their own. Each change to an org, its members, projects, project members or service accounts, and each API key registered or revoked, is its own event in the same transaction (`org.created`, `org.member.added`, `org.member.role_changed`, `org.member.removed`, `project.*`, `service_account.created`, `service_account.keys_revoked`, `api_key.created`, `api_key.revoked`, …), with the org, the user and role, and `by`, who did it. **`GET /v1/orgs/{org}/audit`** (`org:admin`; `anastroctl org audit`) lists the org's, newest first, filtered by actor, acting-as, project, action (an operation or event type), decision, a time range and ID; **`GET /v1/cluster/audit`** (`cluster:admin`) the whole cluster's. `anastroctl org audit` takes the same filters (`--acting-as`, `--decision`, `--until`). **Ops → Audit** in the UI lists either, the org's for its owners and admins and the cluster's for `cluster:admin`: a table of when, action, actor, acting-as (with `via mcp`), credential, resource (linking a project or thread), decision and request ID, with each record's payload, every filter, and paging back by ID. Not yet: the OTLP export.

### 18.8 Orgs

- Every user gets a **personal org**, which they own, when their account is created. Anyone can create more orgs and invite people to them; a user can belong to several, and the org switcher appears once they do.
- Each org has its own KEK, created by `keyd` when the org is created (§13.13), its own storage prefix (`o/<org>/`), its own integrations (GitHub installations, 1Password connections, inference accounts) and its own members and projects.
- Org owners and admins manage the org; cluster admins operate the cluster and can see org metadata, but cluster roles don't grant access to an org's threads, machines or files without membership.

What's built so far: `/v1/orgs` (yours, personal first, with your role; create, rename, delete), `/v1/orgs/{org}/members` (admins add and remove members; only owners make, change or remove owners, and an org always keeps one; `POST /v1/orgs/{org}/leave`), `/v1/projects` (the ones you can see; any org member creates one and owns it), `/v1/projects/{id}` and its `members`, service accounts under `/v1/orgs/{org}/service-accounts`, `/v1/projects/{id}/service-accounts` and `/v1/service-accounts/{id}`, and `GET /v1/cluster/orgs` for cluster admins (metadata only). A personal org has its owner as its only member and goes with them; deleting a shared org or a project is refused while something outside the `auth` schema still references it. Invites are §18.3's. In the UI, the org name atop the sidebar is a menu: your orgs to switch between (your personal one marked), New org (a name, and you're switched into it as its owner) and Org settings. Settings → General lists your orgs and lets owners rename the current one and delete a shared one; the palette has New org and Switch org. Not yet: each org's KEK, storage prefix and integrations.

### 18.9 Configuration and CLI

```toml
[auth]
api_key_max_ttl = "90d"
```

```
anastroctl users list | invite <email> [--role] [--project] | disable <user> | set-role <user> <role>
anastroctl [--org <org>] org list | create <name> | rename <name> | delete | leave | members [add|remove|set-role] | audit
anastroctl projects list | create <name> | rename <p> <name> | delete <p>
anastroctl projects members <project> [add|remove|set-role]
anastroctl account device list | approve <join string> | link | revoke <device>
anastroctl account key create [--project] [--scope] --ttl 30d | list | revoke <id>
anastroctl org service-account create <name> --project <p> | token <name>
anastroctl whoami
anastroctl audit [--user] [--project] [--action] [--since]
```

What's built so far: `anastroctl org …` (alias `orgs`), `anastroctl project …` (alias `projects`) and `anastroctl org service-account list | create <name> [--project] --role | revoke-keys | delete`, over iroh with the device key. Each acts in one org: `--org` (or `ANASTRO_ORG`), else the context's `org` in the client file (§5.5), else your personal org; projects and service accounts are named within it, and `org list` marks the current one. Org audit is `anastroctl org audit [--user] [--project] [--action] [--since] [--limit]`. `[auth]` is built: `api_key_max_ttl`; keys from the removed browser sign-in (`passkeys`, `session_idle`, `session_max`, `step_up`, `trusted_proxies`, `oidc`, `cloudflare_access`) are refused with a message naming them. `anastroctl org invite create | invites | uninvite | recover` are invites and recovery links, and `anastroctl cluster recover` the operator's (§18.3); `anastroctl account key create | list | revoke` API keys (§18.2). `anastroctl ui` opens the web UI as this device (§15.1). Not yet: `users list | disable | set-role`, and a cluster-wide `audit`.

## 19. Git access and secrets

A machine usually needs two things beyond its files: access to its project's GitHub repositories, and some secrets (API keys, `.env` files). Both are **org integrations**, configured once per org and used by every project in it, and both follow one rule: **a machine never holds a long-lived credential.** Everything reaches a machine just in time, through its host agent, minted or resolved by the control plane for that specific machine, scoped to its project and its acting-as user (§18.6), and revoked with them (§18.4).

### 19.1 GitHub App

**One GitHub App per cluster.** `anastroctl apps github setup create` (or Settings → Integrations → GitHub in the UI, for a `cluster:admin`) registers a GitHub App for this cluster using GitHub's app-manifest flow: one click on GitHub, with the right permissions and the webhook URL on the cluster's public hostname (§11). The app's ID and private key go into the internal secret store (§8).

| App permission | Why |
|---|---|
| Contents: read and write | Clone, fetch, push |
| Pull requests: read and write | Open PRs, read PR status |
| Metadata: read | Required by GitHub |
| Checks and commit statuses: read | Show CI status on threads |
| Issues: read and write | Receive comments on pull requests' conversations, which GitHub sends as `issue_comment` only to apps with it; and let agents read, open and comment on the repository's issues with `gh` (§19.3), as far as the installation has accepted: apps made with Issues: read need it raised on GitHub, and each installation to accept it |
| Email addresses: read (account) | Offer linked users their verified emails as commit emails (§19.2) |
| Administration: read and write (optional) | Only if the org lets Anastro set up the branch ruleset (§19.2) |

**Installations belong to orgs.** An Anastro org admin installs the app on one or more GitHub organizations or user accounts and picks repositories there; those installations are the org's git access. Each **project** then selects repositories from its org's installations and grants them read-only or read-write.

**Linking users' GitHub accounts** (Settings → Account → GitHub, through the same app's user authorization) is optional but recommended. It lets commits be attributed to the person who started the thread (by the account's no-reply address, or one of its verified emails the user picks there), and with `require_user_access = true` the control plane checks, before minting a token, that the acting-as user can access the repository on GitHub themselves, so Anastro never widens anyone's access.

**Webhooks** (installation changes, pull request and check events) arrive through Cloudflare Tunnel, on the hooks hostname (§11.5). Without a public hostname, the control plane polls instead, at the cost of slower PR status.

**A thread's pull requests** are the ones linked to it, each in one of its project's repositories, each linked one of three ways: a person links it from the thread's Linked pull requests tab (its URL, `owner/name#12`, or `#12` when the project has one repository), the agent opens it through Anastro (`pull_request_open`, from a branch it pushed), or the agent links one it opened otherwise (`pull_request_link`). Links are explicit, including when the host proxy handles a push, so a rollback or another thread on the same repository cannot attach the wrong pull request. The panel reads what each is now from GitHub, with an installation token for its repository (pull requests read, contents, checks and statuses read), kept in `apid`'s memory until five minutes before it expires and never given to a machine. What you do from the panel is done on GitHub **as you** when you've linked your GitHub account, through your user-to-server token, so GitHub checks your own permissions and shows your name; otherwise **as the app** (`<slug>[bot]`) with a write installation token, only where the project grants the repository write, and never with `require_user_access`, which leaves acting to linked accounts. The panel says which before you act. GitHub keeps files viewed per person, so ticking them takes a linked account. Project editors act (viewers read), every action is a `github.pull_request_action` event with the Anastro user and the GitHub identity it went as, and the agent opens pull requests as its acting-as user, the same way.

What's built so far: the app, in `integrations.github_app`, its private key, client secret and webhook secret sealed with `integrations/kek` (below), not in the internal secret store (the Postgres store of §8.2 isn't built). `anastroctl apps github setup create` runs the manifest flow from the operator's machine: `apid` (`POST /v1/integrations/github/app/manifest`, `cluster:admin`) returns the manifest and GitHub's form URL with a one-time state, the CLI serves a page on a loopback port that posts it, and GitHub's redirect back to that port brings the code it finishes with (`POST /v1/integrations/github/app/conversions`). The manifest asks for the permissions above (administration only with `--administration`), is private unless `public` (`--public`; the UI's create dialog has it on), since GitHub lets only a private app's owner install it, the webhook, setup URL, events and a third callback (the hooks hostname's redirect store, §11.5) only with the tunnel's `cloudflare.hooks_hostname`, and two callbacks for users' links: a loopback one (`http://127.0.0.1/callback`, any port), for `anastroctl apps github account link` and `anastroctl ui`, which relays it to the UI's `/settings` at its own origin; and the apps' deep link (`anastro://github/callback`), which the desktop and phone apps take to `/settings` in their window, since they open GitHub in the system browser. Apps made before the deep link need it added to their callback URLs on GitHub. `anastroctl apps github setup import` registers an app made by hand (`PUT /v1/integrations/github/app`); `setup status` shows it and its bot (`<slug>[bot]`, whose user ID gives the bot's no-reply email). Installations are `integrations.github_installations`, each linked to at most one org: `anastroctl apps github installation add` prints the app's install link with a state bound to the org and the caller, and GitHub's setup redirect (`GET /v1/integrations/github/setup`, public) links the installation once two things vouch: the state says which org it's for, and the installing user's linked GitHub account reaches the installation the redirect names (`GET /user/installations`), since that ID is only the browser's word; without a linked account it refuses (409) and keeps the state for a claim. A link with a state (`POST /v1/orgs/{org}/github/installations`) is checked the same way; `apps github installation link <id>` links one without that state, for cluster admins only, so an org admin can't claim another org's installation. GitHub sends every install to the app's one setup URL, which the desktop and phone apps and a local `anastroctl ui` can't be, and a cluster without a public hostname may have none, so an install also finishes without it: `POST /v1/orgs/{org}/github/installations/claim` (`org:admin`) takes the install's state, without spending it until something links, and links the installations made since the install began (GitHub's `created_at`, less five minutes for clock skew) that no org has and that the caller's linked GitHub account reaches (`GET /user/installations` with their own token; 409 without a linked account). Their GitHub access vouches for them, as it does on the setup redirect. Settings → GitHub opens GitHub beside the page (a new tab, or the system browser in the apps) and claims on focus, on reconnect and every ten seconds while the install is under way; `apps github installation add` claims every five seconds until it links. A cluster admin can still link any installation no org has. `apps github installation list [--all]` lists the org's (or, for cluster admins, every installation GitHub reports, refreshed). Projects take repositories with `anastroctl project repo --project <p> add|remove <owner/repo> [--write]` (`project:owner`): `apid` asks GitHub which installation covers the repository and refuses one the org hasn't linked. `GET /v1/projects/{project}/repos/available` (`project:owner`, `anastroctl project repo available`) lists what the org's linked, unsuspended installations cover, each read with a metadata-only installation token revoked right after, so owners pick from a list instead of typing names. Users link their account with `anastroctl apps github account link` (the app's user authorization, through a loopback redirect; the user-to-server token sealed in `integrations.github_users`, refreshed when it expires). `GET /v1/integrations/github/user/emails` lists the addresses their commits can use: the no-reply address, then the account's verified emails from `GET /user/emails` with their own token, primary first; when GitHub refuses (the app lacks "Email addresses: read", or the user hasn't accepted it), 409, saying to add the permission and link again. `PATCH /v1/integrations/github/user` sets `commit_email` (migration 0039): null or the no-reply address clears it, anything else must be one of those verified emails, checked with GitHub then, and each change is a `user.github_commit_email_set` event. Relinking the same GitHub account keeps the choice; linking another clears it. `anastroctl apps github account email [<address> | --noreply]` lists, sets and clears it. The same PATCH sets `commit_name` (migration 0088), the name commits use instead of the GitHub profile's (else the login): null or blank clears it, at most 128 characters, without angle brackets or control characters, each change a `user.github_commit_name_set` event. It's the user's, so relinking any account keeps it. A field left out of the PATCH stays as it is. `anastroctl apps github account name [<name> | --profile]` shows, sets and clears it. Webhooks (`POST /v1/integrations/github/webhook`, checked against the webhook secret) are hints, never trusted for state: the signature covers the body but not when it was sent, so a body (with its event name) handled in the last week is ignored (`integrations.github_deliveries`, migration 0094, by SHA-256), and an installation event, whatever its action, re-reads the installation from GitHub and records what GitHub says (gone on a 404). They record installations created, deleted, suspended and unsuspended that way, and turn pull request, check and status deliveries into `github.*` events, whose state, conclusion and SHA are the payload's, for display; nothing decides on them, and pull request deliveries only mark linked rows to fetch again. A thread's pull requests (migration 0031, `threads.pull_requests`: thread, repository, number, how it was linked, who linked it, and the agent's review guide) are `GET`/`POST /v1/threads/{id}/pull-requests` (list, each with GitHub's state now or why it couldn't be read; link) and `POST …/pull-requests/open` (the agent's), and per pull request under `…/pull-requests/{owner}/{name}/{number}`: `GET` (summary, checks, the timeline of commits, reviews and comments in order, merge methods the repository allows, the guide, and `acting_as`: who acting would be and whether you can), `DELETE` (unlink), `GET …/files` (each file's patch, and your viewed state with a linked account), `POST …/reviews` (`comment`, `approve`, `request_changes`), `POST …/actions` (`merge` with a method and the head it was looked at, `close`, `reopen`, `ready` through GraphQL's `markPullRequestReadyForReview`), `PUT …/viewed` (GraphQL's `markFileAsViewed`) and `PUT …/guide`. Reads take `project:viewer`, acting `project:editor`; thread tokens list, link, open and write guides, but don't review, merge or close. Linking and unlinking are `thread.pull_request_linked` and `thread.pull_request_unlinked` events. The sidecar's tools are `pull_request_open` (asking first in supervised mode), `pull_request_link` and `pull_request_guide`. Tests run all of it against the fake GitHub (pull requests, files, commits, reviews, comments, checks, merges, GraphQL for ready and files viewed, and who did each), as the app and as a linked user. Settings → GitHub in the UI does the same: for cluster admins, the manifest flow (posting GitHub's form from the page, with the UI's origin as `ui_url`) or importing an app, and linking installations no org has; for org admins, installing and unlinking; and in Settings → Account, the personal page, everyone links their account and picks its commit name and email. Each project's settings page (`/projects/{id}/settings`, from the project's menu in the sidebar) holds what the project sets for itself: its members, its repositories (picked from `…/repos/available`, read only when the picker opens), its secrets, machine tokens and machine defaults; the org's GitHub, Secrets and Inference pages link to it. A manifest with `ui_url` adds the UI's `/settings` to the app's callback URLs, for account links, and makes `/settings/github` the setup URL when the UI has its own hostname or the cluster has no public one, but never a local proxy's `<nonce>.anastro.localhost` origin, which lasts one launch, so GitHub sends an install back to the page, which links it with its state (the org the install began in is kept in the browser's session storage). Line comments and replies are `POST …/comments`, with a head SHA and diff side for new comments. Editors and thread tokens can comment, with supervised agent calls gated by `pull_request_comment`; thread tokens still cannot approve or merge. The Code tab posts from the gutter, and Timeline replies to existing comments. Signed PR, review, check and status webhooks update linked rows only in the installation's org; `GET …/pull-requests/events` streams invalidations to open panels, with the minute refresh as a fallback. `PUT …/pull-requests/{owner}/{name}/stack` and `pull_request_stack` set an explicit bottom-to-top chain of already-linked PRs in one repository. Each layer must target the preceding layer's branch. Merge refuses an unmerged dependency; after that dependency merges, it retargets the child to the parent's base before merging. It does not rebase or force-push. Migration 0075 stores dependencies and webhook revisions. Without a public webhook endpoint, open panels continue polling GitHub once per minute.

### 19.2 Git identity and branch policy

Each org has git settings (Settings → Git), used for every new machine in the org:

| Setting | Default | Options |
|---|---|---|
| Commit author | The machine's acting-as user: the user who started the attached thread, or the machine's owner (the name they chose, else their linked GitHub name, and the no-reply email or the verified email they chose); the bot if they haven't linked GitHub | The bot (`<app>[bot]`), or a fixed name and email |
| Committer | The bot | The author |
| Trailers | None | Templates, e.g. `Co-authored-by: {user.name} <{user.github_email}>` |
| Branch prefix | `anastro/` | Any prefix; agents create branches as `{prefix}{thread-or-machine-slug}` |
| Commit signing | GitHub-verified commits for UI commits | `git push` only (unsigned) |

- **Verified commits.** Commits made with the UI's Commit button, or the `git.commit` tool, are created through GitHub's API by the app, so GitHub marks them verified. Plain `git push` from the machine works too, unsigned.
- **Branch protection.** An installation token can't be limited to particular branches. To keep agents off default branches, Anastro offers to create a GitHub ruleset per repository (protect the default branch; let the app push only under the branch prefix) when the app has administration permission; otherwise it shows the ruleset to create by hand and warns on projects without one. An optional git proxy on the host (`[git] enforce_branch_prefix = true`) rejects pushes to other refs before they reach GitHub.
- Pushes, PRs and merges are **external side effects** (§14.7): rolling a thread back past one shows what remains on GitHub.

What's built so far: the settings (Commit identity and branches in Settings → GitHub for org admins, everyone else reading them; `GET`/`PUT /v1/orgs/{org}/git`, `anastroctl org git [--author bot|user|fixed] [--author-name] [--author-email] [--committer bot|author] [--branch-prefix] [--trailer …]`), with the defaults above. A machine doesn't get them in its git configuration: the host agent adds them to the environment of every process it starts there (`GIT_AUTHOR_NAME`/`EMAIL`, `GIT_COMMITTER_NAME`/`EMAIL`, from the acting-as user's linked account, with their chosen commit email, or the bot; `{user.github_email}` in trailers is that email too; `ANASTRO_GIT_BRANCH_PREFIX`; the trailers, filled in, as `ANASTRO_GIT_TRAILERS`), with the secrets of §19.6. The guest's commit-message hook appends rendered trailers once. `git anastro-branch [slug]` and `git_branch` create a branch with the org prefix, defaulting to the thread or machine ID. `git anastro-commit <message>`, `git_commit`, and the Diff panel's Commit button commit staged regular files through GitHub's `createCommitOnBranch`, checking the expected remote head, then fetch the resulting object and compare-and-swap local HEAD without changing the index or unstaged files. The branch must already exist remotely. GitHub chooses the signed identity: the linked account, else the app; configurable author/committer names apply to ordinary local Git commits. The API adds the org's trailers. The org's unsigned mode uses ordinary `git commit`. GitHub's file API does not represent symlinks, executable modes or submodules; the helper rejects those staged additions and asks for an unsigned Git commit. `[git] enforce_branch_prefix` now reaches apid and the host gateway: smart-HTTP receive-pack commands are checked before any pack reaches GitHub, including every ref in multi-ref pushes. With enforcement on, credentials given to the guest have read-only contents permission; scoped write credentials stay in the broker. Migration 0076 marks old guest write credentials for revocation when enforcement is enabled. Guest HTTPS pushes use the gateway automatically. Pushes are limited to 64 MiB per request. Tests use fake GitHub APIs and isolated repositories, not a live repository. Not yet: creating GitHub rulesets automatically.

### 19.3 Git credentials inside a machine

At machine creation, the guest's git configuration gets the org's identity settings and `credential.helper = anastro`; `gh` is wired to the same helper. The helper is a small binary in every guest image and Mac VM.

```mermaid
sequenceDiagram
    participant G as Machine (git → git-credential-anastro)
    participant H as Host agent
    participant A as apid
    participant GH as GitHub
    G->>H: credentials for github.com/acme/api (vsock or local socket)
    H->>A: git credential request for machine M (iroh, host identity)
    A->>A: Cedar: repo is in the project, mode allows write, acting-as user still a member, optional GitHub access check
    A->>GH: installation token for this repository only, contents write, 1 h
    GH-->>A: token
    A-->>H: token + expiry
    H-->>G: token (helper keeps it in memory until expiry)
    G->>GH: clone / fetch / push
```

- Tokens are minted per repository and per permission, live at most an hour, and are never written into the workspace, so they never land in a snapshot and can't come back through a rollback or fork.
- Every mint is an audit event tied to the machine, its thread (if attached) and its acting-as user. Removing the user from the project, or the repository from the project, makes the next request fail.

What's built so far: the guest image's `/etc/gitconfig` sets `credential.helper = anastro` and `credential.useHttpPath` for `https://github.com`, and `git-credential-anastro` (in every guest image) asks the host agent over vsock: the guest connects to the host's port 1025, which Cloud Hypervisor hands to the Unix socket `vsock.sock_1025` beside the machine's own, so the socket a request comes in on names the machine (only the user Cloud Hypervisor runs as can reach it). The host agent asks `apid` on `anastro/agent/1` (`POST /v1/agent/machines/{id}/git-credential`), which answers only the host agent of the host the machine is placed on, and keeps the token in its own memory until five minutes before it expires; `git credential reject` drops it. `apid` mints per repository: the repository must be one of the project's, from an installation the org still has, unsuspended; write when the project grants write and the acting-as user (the attached thread's, else the owner, a user or a service account) is at least `editor` there, read when they're a viewer, nothing when they're neither; with `require_user_access`, no more than the user's own permissions on GitHub, through their linked account. Each mint is a `git.credential_minted` event (machine, thread, acting-as user, repository, access), and the token is kept sealed (`integrations.git_tokens`) until it expires: every `apid` checks every 30 seconds, and at once when a repository is removed, for tokens whose machine is destroyed, whose repository left the project (or lost write) or whose acting-as user left it, and revokes them on GitHub. `gh` is in every guest image behind a wrapper that resolves `-R`/`--repo`, `GH_REPO` or origin to one repository and gives `gh` no token: `GH_TOKEN` is that repository's name, and a config in a private temporary `GH_CONFIG_DIR` sends `gh`'s requests (`http_unix_socket`) over a socket only that run can reach, to the gateway (§17.4). The host agent sends requests with `Host: api.github.com` to `apid` (`/v1/agent/machines/{id}/github/...`, the machine's host only), with the repository the placeholder names in `x-anastro-github-repo` and without the guest's `Authorization`. `apid` takes the repository from the path (`repos/{owner}/{name}/...`), else that header (GraphQL), and checks on every request that it's one of the project's and the acting-as user still a member; it adds an installation token for that repository alone, kept in its memory by machine, acting-as user, repository and write until five minutes before it expires and dropped when GitHub refuses it, so the token never reaches the machine and can't be used from anywhere else. The token has contents read (pushes go through git), pull requests read or write as the git credential's access is, and issues as far as the installation has accepted them (write only with write access). Reads pass. Changes are limited to issues and pull requests: creating, editing, labels, assignees, reviewers, comments and reviews over REST, and over GraphQL a mutation only when each of its top-level fields, spelled out without fragments, is one of a list (`createIssue`, `createPullRequest`, `addComment`, `updatePullRequest`, …). Merging, approving and closing pull requests are refused, as on the panel (§19.1): `pulls/{n}/merge`, reviews with `APPROVE`, `state: closed`, and those values in a mutation's arguments or variables. Paths with dot segments (`%2e` too) are refused, since URLs resolve them. Each change is a `github.api_write` event (machine, thread, acting-as user, repository, what, GitHub's status). The git credential itself now carries contents and metadata only. `gh` acts as the app; Anastro's own PR and verified-commit APIs use the linked account when present without giving its OAuth credentials to the guest. No provider or app private key reaches a machine. Mac VMs use the same helper through the SSH-forwarded host socket.

### 19.4 Secrets come from 1Password

Project and agent secrets come only from **1Password**. (The internal secret store of §8 holds the cluster's own credentials: storage keys, the tunnel token, signing keys, the GitHub App key, inference accounts, and the 1Password service account tokens below. Users never put workload secrets there.)

**Connecting a vault.** Anastro uses a **1Password service account**: unattended, scoped to chosen vaults and permissions, and revocable instantly from 1Password. Service accounts can't read Personal, Private or Employee vaults, so the user creates a dedicated vault for Anastro.

1. In 1Password: create a vault such as `Anastro – acme`, move or copy into it what agents may use, and create a service account with access to that vault only: in the **Developer** section of 1Password.com, or with the `op` CLI on your own machine, `op service-account create "Anastro acme" --vault "Anastro – acme:read_items"`. Add `write_items` on a vault to let agents save secrets there (§19.7).
2. In Anastro: Org settings → Secrets → **Connect 1Password**, paste the token (a sensitive action, so it needs a device key), confirm which visible vaults the org may use and which of them is the **write vault**. From the CLI: `op service-account create … | anastroctl org 1password connect --org acme`, so the token never appears on screen.

| Connection | Who uses it |
|---|---|
| **Org connection** (several allowed) | Every project in the org, for the vaults the org admin enabled |
| **Personal connection** | Only the user who added it, only for threads and machines acting as them, for vaults they control |

The service account token is stored in the internal secret store and used only by the **1Password resolver**, a sandboxed `anastrod opd` role on control-plane nodes. It is never sent to machines. The resolver reaches 1Password through **1Password's JavaScript SDK**, in a sandboxed helper of its own (there's no official Rust SDK), or talks to an org's 1Password Connect server when `connect_url` is set. The SDK is what 1Password licenses for distribution inside an application (its API and SDK terms, §2.1(b)); the `op` CLI is a developer tool they don't let third parties redistribute, so the image doesn't carry it. Turning 1Password on is a config change: `[integrations.onepassword] enabled = true` and the `onepassword/kek` that `cluster bundle init` generates. Anastro reminds the org before a token expires; rotating means connecting a new token and deleting the old service account.

What's built so far: `anastrod opd`, its own unit (`anastro-opd.service`, user `anastro-opd`, a socket in `/run/anastro-opd` only `apid`'s group can enter, no state). It holds `onepassword/kek` and keeps nothing: `apid` keeps each connection's token as `opd` sealed it (`integrations.op_connections.sealed`), bound to the connection's ID, and sends it with every request, so `apid` can't read a token once it's connected and no other process holds one. Without `connect_url`, `opd` opens the token and passes it, per request, to **`anastro-op-sdk`** (`op-sdk/`, `nix/op-sdk.nix`): `@1password/sdk` behind a Unix socket, a client of its own for each request and dropped after it, nothing kept between them. The SDK's core is WebAssembly, which needs memory both writable and executable, so it runs apart from `opd` (whose unit forbids that, and which holds the key): `anastro-op-sdk.socket` (`/run/anastro-op-sdk/op-sdk.sock`, owned by `anastro-opd`, mode 0600), which `machined` starts and whose first connection starts `anastro-op-sdk.service`, a `DynamicUser` (so adding it moves no static user's ID) with no credentials, no state and no core dumps. Its operations are `opd`'s (vaults, items, an item by ID or title, resolve, save); `resolve` is the SDK's `secrets.resolveAll`, one batch for a machine's references, after `opd` drops ones it can't parse. Errors come back as `opd`'s `OpError`: the SDK's refusals of the token are `auth`, which breaks the connection, its rate limits `rate_limited`. The helper logs each request's operation, status and duration, never a token or a value. With `connect_url` it talks to the Connect server's REST API instead, and `anastro-op-sdk` isn't started. Connecting (`anastroctl org 1password connect [--personal] [--vault …] [--write-vault]`, the token on stdin or a prompt; `POST /v1/orgs/{org}/secrets/connections`) checks the token by listing its vaults; org connections are for org admins, personal ones for any member, for their own machines and threads. `secrets connections`, `secrets connection <id> --vault … --write-vault …` and `secrets disconnect <id>` manage them. A token 1Password refuses marks its connection broken (an event, `secrets.connection_broken`). Connecting needs a device key (§18.2). Settings → Secrets in the UI connects them (the token pasted, asking for a fresh sign-in inside the dialog), then picks the enabled vaults and write vault; lists the org's and your personal connections, broken ones with why; and disconnects. `whoami` reports `onepassword` for a user, true only where `opd` runs, and with it false the UI shows no Secrets page in the settings nav or search and no secrets in project settings; the page itself, opened by its URL, says how to turn 1Password on. Not yet: expiry reminders, and limiting personal connections to vaults the user controls.

### 19.5 Declaring and binding secrets

The repository says **what** it needs; the project says **where it comes from**:

```toml
# .dwfs.toml (in the repo)
[[secret]]
name = "STRIPE_KEY"        # exposed as an env var with this name
env  = "STRIPE_KEY"

[[secret]]
name = "app-env"
path = ".env"              # written as a file in the local layer (never snapshotted)
mode = "0600"
```

```
Project settings → Secrets (or anastroctl project secret bind)
STRIPE_KEY  →  op://Anastro – acme/Stripe test/credential      approval: none
app-env     →  op://Anastro – acme/api .env/notesPlain          approval: first-use
```

- The binding picker browses the org's enabled vaults and shows item and field names, never values.
- Starting a machine that needs an unbound secret shows "this project needs `STRIPE_KEY`" with the picker inline, in the thread or the CLI.
- Different orgs can bind the same repository to different vaults.
- **Approval** per binding: `none`, `first-use` (a project editor approves the first time each machine needs it) or `every-use`.

What's built so far: bindings (`anastroctl project secret bind --project <project> <NAME> op://… [--approval none|first-use|every-use] [--connection]`, `unbind`, `PUT`/`DELETE /v1/projects/{p}/secrets/{name}`, project owners) name a field of an item in a vault the connection has enabled, which `opd` checks exists without reading it; the picker is `secrets items <connection> <vault>` and `secrets fields …` (names and references, never values). `secrets list <project>` shows bindings, when each was last resolved, and the names machines declared that nothing is bound to ("this project needs …", recorded when a machine asks). `every-use` approvals hold for one boot of the machine, `first-use` for the machine's life; approvals are `secrets approvals` and `secrets approve <project> <id> [--deny]` (`project:editor`, people only, so never a thread). A machine also gets the project's bindings it doesn't declare, as environment variables by their names, which is how a save with `--bind` reaches later machines. In the UI, each project in Settings → Secrets binds (from the needed names too), changes and unbinds, with the picker: a connection, an enabled vault, its items filtered by title, and an item's fields, or an `op://` reference pasted. Not yet: the inline picker in a thread when a machine needs an unbound secret.

### 19.6 How secrets reach a machine

1. **At machine start and every resume**, the host agent asks `apid` for machine M's secrets.
2. `apid` checks each binding with Cedar (binding exists, acting-as user is a project member, approval satisfied), and the resolver reads the values from 1Password. Values are cached in memory for that machine only; 1Password service accounts are rate-limited (about 1,000 reads an hour per token on Teams, 10,000 on Business, plus daily caps), so nothing is read per command.
3. The values go to the host agent encrypted to its iroh key, then into the machine:
   - **env** secrets are added to the environment of processes started on the machine (bash steps, `[[service]]`s, terminals), never to a global file;
   - **file** secrets are written into the local layer with their mode, and removed when the machine is released.

   On Linux, values stay on the host and are passed to the guest agent over vsock per process. The guest agent gives each exec and terminal the request's environment over a fixed base and writes it nowhere.
4. **Scrubbing.** The host agent removes every resolved secret value, including base64 and URL-encoded forms, from command output before it reaches the model, Pi's log, or the UI, replacing it with `[secret:STRIPE_KEY]`.
5. **Revocation and rotation.** Removing the user, the binding, or the connection drops cached values and fails the next request; running threads pause. Every resume re-resolves, so a value rotated in 1Password reaches the machine at its next resume.

Secrets never enter snapshots, so rollbacks and forks re-inject them like any resume. A brokered mode, where the machine gets only a placeholder and the host's egress proxy substitutes the real value on requests to allowlisted hosts, is deferred (§21).

What's built so far: on every start (the first command after a boot) the host agent reads the workspace's `[[secret]]`s from `.dwfs.toml` and asks `apid` for the machine's secrets (`POST /v1/agent/machines/{id}/secrets`, the host's own machines only), and asks again every 30 seconds (5 while an approval is pending) with the version it holds: `apid` answers `unchanged` from Postgres alone unless a binding, approval, connection or the acting-as user's membership changed, so 1Password is read once per boot. The values travel on the host agent's iroh connection, which is encrypted to its key; `apid` keeps none. Env secrets join the machine's spec env and git identity under each exec's own environment; file secrets are written by the host agent into the workspace (with their mode, created exclusively, never through a symlink out of it), so they land in the local layer when the workspace is a DWFS mount, and are removed when the machine stops or its secrets change. A machine whose acting-as user left the project loses everything at the next check. Exec output (stdout and stderr, so what bash steps, Pi and the UI see) is scrubbed in the host agent: each value, its four base64 forms and its percent-encoded form, and each line of a multi-line value, becomes `[secret:NAME]`; a stream holds back what could be the start of a value split across chunks until the next chunk or the exit. Terminal output is scrubbed chunk by chunk, without holding anything back so typing stays live: a value split across two reads gets through there. Values shorter than 6 bytes aren't scrubbed. While no control-plane node answers, running machines keep their values. Terminals and supervised `[[service]]` processes receive the same environment secrets. Not yet: dropping values the moment a binding goes (it's the next check).

### 19.7 Agents saving secrets

Agents sometimes create secrets: a restricted API key, a webhook signing secret, a generated password. They save them to 1Password **without the value ever passing through the model**:

```bash
# inside the machine: the value is piped, never printed
stripe api_keys create --restricted ... --format json | jq -r .secret \
  | anastro-secret save STRIPE_RESTRICTED_KEY --kind api-credential --host api.stripe.com --bind
# output seen by the agent:  saved STRIPE_RESTRICTED_KEY → op://Anastro – acme/api · STRIPE_RESTRICTED_KEY (pending approval)
```

- `anastro-secret` is in every guest image (and is a Pi tool, `secret.save`, for thread agents). It reads the value from stdin, a file or an env var, and hands it to the guest agent; it goes to the host agent and then `apid`, never into command output. The value is added to the machine's scrub set immediately.
- **Destination:** the org's write vault, which must be a vault the connection has `write_items` on. Without one, saving is disabled and the agent is told so.
- **Item format:** a new item titled `{project} · {NAME}`, of the requested kind (API credential, password, secure note or document), tagged `anastro`, `project:{project}`, `machine:{machine}` and `thread:{thread}` when attached, with a note linking the thread, the acting-as user and the time.
- **No overwrites by default.** Agents create new items. Replacing an existing value (`--replace`) works only for items Anastro created for the same project, and always needs approval.
- **Approval:** `[secrets] save_approval` per project, default `always`. The approval card shows the name, kind, destination vault, host and the command that produced it, never the value. The approver can rename it or pick another enabled write vault.
- **`--bind`** also binds the name in the project to the new item, so this machine (new processes) and every later machine get it.
- **Rollback:** a save is an external side effect. Rolling back past it keeps the item and offers "delete items created after this point" (only items Anastro created and tagged).
- **Limits:** 1Password allows far fewer writes than reads (about 100 an hour per token on Teams, 1,000 on Business), so saves are queued and retried with backoff and never retried in a loop.
- **Authorization:** `secret.save` requires the acting-as user to be a project editor, the project to allow saving, and the connection to have a write vault; a machine can only save on behalf of its own acting-as user and project. Every save is audited.

What's built so far: `anastro-secret save NAME [--kind] [--host] [--bind] [--replace] [--from-file | --from-env]` in every guest image sends the value to the host agent over the same vsock port as git's helper, with the command line of the shell that ran it; the host agent adds the value to the machine's scrub set first and scrubs it out of that command line, then `apid` (`POST /v1/agent/machines/{id}/secrets/save`) checks the project allows saving, the acting-as user is an editor and a connection (the org's first, else the user's personal one) has a write vault, and queues it in `integrations.secret_saves` with the value sealed under `integrations/kek`. The agent sees `saved NAME → op://<vault>/<project> · NAME/<field> (pending approval)`. `[secrets] save_approval` and whether saving is allowed are `anastroctl project set --project <project> [--allow-save] [--save-approval always|none]` (`PUT /v1/projects/{p}/secret-settings`), stored per project rather than in a `.dwfs.toml`. `project secret saves --project <project>` are the approval cards (name, kind, host, vault, the command; never the value) and `project secret approve-save --project <project> <id> [--reject] [--name] [--vault]` decides; `--replace` always waits for approval and only replaces an item an earlier save created for the project. A writer in every `apid` takes due saves with `FOR UPDATE SKIP LOCKED`, writes the item (tagged `anastro`, `project:`, `machine:`, `thread:`, with the note) through `opd`, drops the value once it's written or rejected, binds the name with `--bind`, and retries rate limits after 1Password's delay and other failures with backoff, six times. The UI shows each project's saves (waiting, failed, and the last few others, with the command) to save or reject, and its `allow_save` and `save_approval`. Change on a waiting save approves it under another name or into another enabled vault of its connection. Not yet: the Pi tool `secret.save`, and the rollback offer to delete items created after a point.

### 19.8 Configuration and CLI

Integrations are runtime state, managed in the UI or CLI. `anastro.toml` only switches them on and sets cluster-wide limits:

```toml
[integrations.github]
enabled = true
require_user_access = false      # true: check the acting-as user's own GitHub access before minting

[integrations.onepassword]
enabled     = true
connect_url = ""                 # set to use a 1Password Connect server instead of 1Password's SDK
cache       = "machine"          # resolved values live for the machine's current start only

[integrations.mcp]
allow_private = false            # true: MCP servers at internal addresses (dev clusters only, §19.9)

[git]
enforce_branch_prefix = false    # host-side git proxy rejects pushes outside the branch prefix
```

```
anastroctl apps github setup create | app status
anastroctl apps github installation list [--org]                   # list, link to org
anastroctl project repo available --project <project>
anastroctl project repo add|remove --project <project> <owner/repo> [--write]
anastroctl org git [--org] [--author bot|user|fixed] [--branch-prefix anastro/]
anastroctl org 1password connect [--org | --personal] [--write-vault <name>]
anastroctl org 1password list | delete <id>
anastroctl project secret bind --project <project> <NAME> op://… [--approval none|first-use|every-use]
anastroctl project secret list --project <project>                         # names, sources, last resolved; never values
```

What's built so far: the `[integrations.*]` and `[git]` settings above. `apid`'s integrations need `integrations/kek` and `opd` needs `onepassword/kek`, 32 random bytes each that `anastroctl cluster bundle init` generates; both are *wanted* secrets (§8.7): a node without them runs, with the integrations off. `machined` gives `apid` the key file whenever the node has it (connectors, remote MCP servers, need no switch, §19.9), `[integrations.github]` and `https://<cloudflare.hooks_hostname>`, and starts `opd` with its key as a systemd credential when `[integrations.onepassword]` is on and the key is there, with `anastro-op-sdk.socket` unless `connect_url` is set. Tested against recorded GitHub and 1Password Connect APIs and a fake `anastro-op-sdk` on its socket (`crates/integrations/src/fake.rs`, `crates/integrations/tests/fixtures`), the helper against a faked SDK client (`op-sdk/src/ops.test.ts`), on Postgres (`crates/api/tests/integrations.rs`), and the host agent's delivery and scrubbing with the stand-in guest (`crates/hostagent`); not yet against a real VM, GitHub or 1Password.

### 19.9 Connectors (remote MCP servers)

Threads can use tools from third-party MCP servers, **connectors** (Linear, Sentry, GitHub's MCP, an internal one). It's the opposite direction of Anastro's own MCP server (§18.2): here `apid` is the MCP *client*, and the model is the gateway's (§17.3): credentials stay in `apid`, and the sidecar never sees them.

**Servers are org integrations.** An org owner or admin adds one, and every project in the org can use it unless it's restricted to some projects:

| Field | Example |
|---|---|
| `name` | `linear`: 1–32 lowercase letters, digits and inner dashes, unique in the org; tools are named after it |
| `url` | `https://mcp.linear.app/mcp`: Streamable HTTP or legacy HTTP+SSE, detected during initialization; `https` only, at a public address |
| `auth` | `none`; `header`: one static header (`Authorization: Bearer …`, `X-API-Key: …`), shared by everyone in the org, sealed; `user_header`: each person supplies their own sealed header; `oauth`: each user connects their own account |
| `projects` | Empty for all of the org's projects, else the ones that may use it |

Adding a server **probes** it first: an `initialize` without credentials (or with the header) says whether it answers, what it calls itself, and, on a 401, where its authorization is described.

**OAuth** follows the MCP authorization spec:

1. **Discovery.** The protected-resource metadata (RFC 9728) from the 401's `WWW-Authenticate: Bearer resource_metadata="…"`, else `/.well-known/oauth-protected-resource` at the server's path and then its root, names the authorization server; its metadata comes from RFC 8414's `/.well-known/oauth-authorization-server`, then OpenID Connect discovery, both with the issuer's path inserted and then appended. A server that publishes neither isn't taken as an OAuth server (the 2025-03-26 revision's default endpoints aren't guessed): it's added with a header instead.

**Only public addresses.** An org admin names the server, and the server names its metadata, authorization, registration, token and revocation URLs, so none of them may point `apid` at the cluster: hosts resolving to loopback, link-local, private (RFC 1918, ULA), CGNAT, multicast, reserved or documentation addresses, or into the cluster's own networks, are refused, for the server's URL, every URL it advertises, and every redirect. Names are checked as they're resolved and the connection goes to the addresses checked, so DNS rebinding can't slip an internal one in. `[integrations.mcp] allow_private = true` turns the check off, for dev clusters.
2. **Client.** The admin may give a client ID (and secret) registered by hand; otherwise `apid` registers itself (RFC 7591) once per server and redirect URI, as a public client (`token_endpoint_auth_method: none`) unless the server issues a secret.
3. **Authorization.** Authorization code with PKCE (S256), the server's URL as the `resource` indicator (RFC 8707), and the scopes the 401 or the metadata ask for. The redirect is `apid`'s `/v1/mcp/oauth/callback`, on the UI's origin (§15.1); with the tunnel on, an app or `anastroctl` connects through the hooks hostname's redirect store instead and claims over iroh (`POST /v1/mcp/oauth/claim`, §11.5). The state is 256 random bits, kept hashed, single-use, for 10 minutes, bound to the user who started it and, when a browser started it, to that browser by the local UI proxy, which holds the state and lets only the callback it expects through (§15.1).
4. **Tokens are per user.** A thread uses its acting-as user's connection (§18.6), so the agent can do on Linear what that person can, and no more. Access and refresh tokens are sealed with `integrations/kek` (§19.1), each connection under its own context; `apid` refreshes them shortly before they expire, or after a 401, one node at a time (a row lock), since refresh tokens may rotate. A refused refresh marks the connection `needs_auth`, the user's Settings page says so, and the thread's tools from that server answer "reconnect linear in Settings → MCP servers". Disconnecting deletes them and revokes them at the authorization server (RFC 7009) when its metadata has a `revocation_endpoint`.

**At run time `apid` is the MCP client.** The sidecar asks `apid`, with the thread token, for the thread's tools, and calls them through `apid`, which attaches the credential:

```mermaid
flowchart LR
    PD["Pi Durable sidecar"] -->|"thread token: list, call"| API["apid<br/>/v1/threads/{id}/mcp/*"]
    API -->|"acting-as user's token, or the server's header"| MCP["MCP server<br/>(Streamable HTTP)"]
    API -->|"sealed tokens, refresh"| PG[("Postgres")]
    API -.->|"discovery, registration, code + PKCE, refresh"| AS["Authorization server"]
```

- Tools surface to Pi as `mcp__<server>__<tool>` (characters outside `[a-zA-Z0-9_-]` become `_`, cut to 64), with the server's descriptions and input JSON Schemas. A thread sees the servers its project may use that need no user credential, or whose OAuth its acting-as user has connected. The others are named in its system prompt with why, so the agent can tell the user to connect them in Settings → MCP servers.
- Each call is a tool call like any other: recorded in the thread's log with its arguments and result, not replayed after a crash (§14.9), and in supervised threads it asks for approval first (§14.6); "always allow" on an MCP call allows that tool in the project from then on.
- `apid` keeps each tool list for a minute per server and user (a connection or disconnection drops it), and starts an MCP session for each list or call. A list session can listen for catalog changes for up to a minute; other sessions close when their request finishes.
- Every call is audited (§18.7): the gate's `audit.request`, and an `mcp.tool_called` event with the server, tool, thread, acting-as user and outcome, never the arguments or results.

**UI.** Settings → **Connectors** lists the org's servers with their status for you (connected, needs authorization, error), and their tools. Admins add one (URL → probe → name and auth) and remove them; anyone connects (the authorization server's page, then back), reconnects and disconnects their own account. MCP calls show in a thread's work log under the server's name.

```
anastroctl connector list                                   # the org's servers, and your status on each
anastroctl connector add <name> <url> [--header 'Authorization: -'] [--client-id …] [--client-secret-file …] [--project …]   # '-': the value from stdin
anastroctl connector connect <name>                         # prints the authorization URL to open
anastroctl connector tools <name>
anastroctl connector disconnect <name> | remove <name>
```

What's built so far: all of the above. The tables are migration 0023 (`integrations.mcp_servers`, `mcp_oauth_clients`, `mcp_connections`, `mcp_oauth_states`), the queries `crates/db/src/mcp.rs`. The client is `anastro_integrations::mcp`: JSON-RPC over Streamable HTTP (`initialize`, `notifications/initialized`, `tools/list` following `nextCursor`, `tools/call`, answers as JSON or an SSE stream, `Mcp-Session-Id` and `MCP-Protocol-Version` carried, the session deleted afterwards) and `mcp::oauth` (discovery, registration, PKCE, `authorization_code` and `refresh_token` grants with `resource`, `none`, `client_secret_basic` and `client_secret_post`, and revocation). `mcp::reach` is the address check: the client's DNS resolver keeps only the addresses allowed (failing with why when none is), a redirect policy checks addresses in redirects (at most 3), every request's URL is checked when its host is an address, and the client uses no proxy. `machined` renders `[integrations.mcp] allow_private` as `ANASTRO_MCP_ALLOW_PRIVATE`, and otherwise the cluster's networks as `ANASTRO_MCP_CLUSTER_NETWORKS`: `network.private.cidr` and the node's interface addresses with their prefixes; the KVM dev cluster allows private addresses. Disconnecting revokes the refresh token, then the access token, each within 10 s, logging a failure; the grant keeps the `revocation_endpoint` it was made with (older grants have none and aren't revoked). The API (tag `mcp`) is `crates/api/src/cluster/integrations/mcp.rs`: `GET`/`POST /v1/orgs/{org}/mcp-servers` (`org:viewer` / `org:admin`), `POST …/mcp-servers/probe` (`org:admin`: reachable, auth required, OAuth found, registration, issuer, a suggested name and auth), `GET`/`DELETE /v1/mcp-servers/{id}` (removing takes `org:admin`), `POST …/{id}/connect` (`{authorization_url, redirect_uri}`), `DELETE …/{id}/connection`, `GET …/{id}/tools`, the public `GET /v1/mcp/oauth/callback` (303 to the UI path the connect named, default `/settings/mcp`, with `mcp_connected=<name>` or `mcp_error=…`), and for the thread's own token only `GET /v1/threads/{id}/mcp/tools` (`{tools, unavailable: [{server, reason}]}`) and `POST /v1/threads/{id}/mcp/call` (`{server, tool, arguments}` → `{content, structured_content, is_error}`). A server without metadata isn't taken as OAuth. The redirect URI is `/v1/mcp/oauth/callback` on the local UI proxy's origin (§18.2); a request that didn't come through one is refused with a hint to connect from `anastroctl ui` or the desktop app. The sidecar (`agents/src/mcp.ts`) asks for each session's tools when it opens the session and creates a thread, and, without holding the message up, with a message once a minute has passed, and installs them as the `anastro-mcp` extension (one Pi registry per session, so a session's threads, forks of one another, share one list; each call is answered as its own thread's user), whose prompt section lists, per thread, the servers in its `unavailable` with their reasons and asks the agent to tell the user to connect one when a task needs it; an MCP tool's always-allow rule is `{tool, pattern: "*"}`, which `remember` on its approval adds (`decide_approval`). Settings → MCP servers is `web/src/routes/mcp.tsx`; the work log names a call `linear · create issue`. Tests: the client and OAuth flow against `mcp::fake` (an MCP server with `echo` and `whoami`, and an authorization server that approves at once and checks PKCE, redirect URI and resource), the client refusing internal servers by address and by name and the metadata URLs a server points at, the API end to end on Postgres with it (adding, probing, connecting through the callback, a reused state, another browser's callback refused, per-user tokens, a refresh after a 401, a refused refresh marking `needs_auth`, disconnecting and its revocation, header servers, project restrictions, the tool cache, no token in the clear), the sidecar's host (a supervised MCP call waiting for approval, then calling apid with the thread token; an always-allow rule; an unconnected server in the system prompt), and the page with the fake API. Server edits use `PATCH /v1/mcp-servers/{id}` and `anastroctl mcp edit`; omitted credentials stay sealed. URL, auth or OAuth-client changes discard connections and pending authorizations and revoke old OAuth grants, as removal does. Per-user headers use `PUT …/{id}/connection` and `mcp connect --header`. Settings provides both flows and browsing for resources, templates and prompts; threads show missing connections. Legacy SSE endpoints must stay on the original server's origin, and redirects preserve the original origin and never downgrade HTTPS. SSE replies are parsed incrementally with bounded response sizes, event sizes, event counts and timeouts; catalog-change notifications invalidate the tool cache during active calls and its notification listener.

The agent's `mcp_request` calls `POST /v1/threads/{id}/mcp/request`, restricted to resource lists, templates, reads and prompt lists/gets. These remain untrusted tool output, never system instructions. Server-initiated form elicitation and text sampling are advertised only for thread calls with a user-interaction handler. They wait on expiring, single-use interactions bound to the acting-as person (`GET /v1/threads/{id}/mcp/interactions`, `POST …/{interaction}`); neither the agent, an API key nor another project member may answer. Elicitation validates primitive field types and constraints and rejects credential fields and unsupported schemas. Sampling shares no implicit thread or other-server context, requires review of its editable prompt before using the org's default inference model, records usage against the user/project/thread, limits output to 4096 tokens, then requires review before sharing the editable result with the server. Cancellation, denial, expiry and server replacement fail closed. Migrations 0065–0069 hold these additions. A per-user connection epoch prevents in-flight callbacks and header probes from restoring a disconnected grant; refresh, disconnect and server edits use a consistent lock order. Human interaction responses recheck current project membership, server access and acting-as identity before disclosure. Remote OAuth callbacks use distinct redirect URIs per server and issuer, and validate the issuer response parameter when supported. Manual clients must register the full redirect URI returned by Connect. The public MCP OAuth flows use transport-derived admission keys as the other authentication flows do, with serialized global storage bounds.

Not yet: replaying `readOnlyHint` tools after a crash, URL-mode elicitation, non-text sampling, and a popup instead of the page's redirect.

---

## 20. Failure modes

| Failure | Detection | Automatic response | Data loss |
|---|---|---|---|
| Replica node dies | Patroni, etcd, agent heartbeat | Cluster continues; alert | None |
| Primary node dies | Patroni (TTL ~30 s) | Failover to sync replica; apps reconnect via multi-host libpq | None (quorum sync) |
| 2 of 3 nodes die | etcd quorum lost | Postgres goes read-only (no safe primary); alert | None; writes blocked until a node returns or manual promote |
| Upgrade breaks boot/health | Boot counter / health gate | Roll back to previous slot, halt rollout | None |
| TPM PCRs change | `secretd` unseal fails | Try quorum unseal; else `Sealed` state + alert | None |
| R2 unreachable | WAL-G errors, archive lag | WAL accumulates on disk; alert at 5 min; disk-pressure alert | None unless disk fills |
| Cloudflare outage | Tunnel down | iroh API path unaffected; UI/HTTPS clients down | None |
| Workload starves a converged node | Slice pressure (PSI), Postgres latency | `workloads.slice` caps hold; scheduler stops placing on the node; alert | None |
| Host agent crashes or restarts | Unit restart | Each machine's Cloud Hypervisor and `virtiofsd` are units of their own and keep running; the new host agent adopts them | None |
| A host loses the control plane | Heartbeat errors | Machines stay as the last heartbeat left them; a VM that exits is started again; nothing is destroyed until a heartbeat says so | None |
| Workspaces store unreachable | Runner upload errors, portability lag | Runners keep working; snapshots seal but don't become Portable; GC pauses; alert | None while runners survive; a runner lost meanwhile resumes from its last Portable snapshot |
| Key provider unavailable | Unwrap errors | Existing mounts continue (keys in `dwfsd` memory); new leases and moves fail; alert | None |
| Primary fails during a head CAS | Patroni | CAS is acknowledged only after quorum commit; runner retries idempotently | None |
| PITR restore of Postgres | Operator-initiated | All epochs bumped, GC paused, location index rebuilt (§13.14) | Runner work after *T* becomes Orphaned, recoverable |
| Pi Durable sidecar crashes | Unit restart, thread lease expiry | Another node claims the thread; Pi resumes from its last checkpoint | None |
| Model provider outage | Model-call errors | Pi retries streaming calls; threads pause with a visible error; other providers unaffected | None |
| Green cluster fails during an upgrade (before cutover) | Replication or verification errors | Upgrade aborts; green is dropped; blue never stopped serving | None |
| Cutover exceeds `max_write_pause` | Cutover timer | Blue returns to read-write, clients resume on blue, upgrade stays in the replicating phase | None |
| Problem found after cutover | Operator | `postgres upgrade rollback` within `rollback_window` (reverse replication) | None |
| Linked subscription needs re-auth | Refresh rejected | Account → `needs_reauth`; threads using it pause; owner notified (UI banner, event) | None |
| Subscription limit reached | Limit error from provider | Account → `limited` until reset; threads pause, or fall back to a paid account if configured | None |
| Codex backend changes incompatibly | Gateway contract errors, smoke test | Affected account kind marked degraded; fix ships as pinned config or image release | None |
| Lost or stolen device | User or admin report | Revoke the device (or disable the user): `revoked_before` makes every token it minted invalid on the next request | None |
| GitHub unavailable | Mint or API errors | Git operations and PR actions fail with a clear error; threads keep running and retry on the next git command | None |
| 1Password unreachable or rate-limited | Resolver errors | Machines already running keep their values; new starts and resumes that need secrets wait and retry with backoff; secret saves queue | None |
| 1Password service account deleted or expired | Resolver auth errors | Connection marked broken; org admins notified; affected projects can't start machines that need its secrets until reconnected | None |
| All nodes lost | — | Manual restore from R2 + `secrets.age` | ≤ `archive_timeout` (~60 s) |

---

## 21. Known limitations and deferred work

**Known limitations (documented for users)**

- **Postgres data directories inside workspaces** aren't portable across operating systems or CPU architectures (on-disk format, alignment, collation). Moving or forking such a machine to a different platform can silently corrupt indexes. Anastro doesn't detect this yet; a detection check is a TODO.
- **Extended attributes are capped at 64 KiB per value**, so large macOS resource forks are rejected with `E2BIG`. Raising the cap (spilling large values into blocks) is a TODO.
- **macOS checkpoints flush the whole Tart VM** with `sync(2)`, not just the workspace mount. Accepted, since those VMs are dedicated to Anastro machines.

**Deferred (not in v1)**

- **External key providers:** cloud KMS (AWS, GCP), OpenBao, customer-owned keys, and attestation-gated key release. v1 uses `keyd` with one KEK per org (§13.13).
- **Self-service recovery codes** for users; v1 recovers accounts with admin-issued recovery links (§18.3).
- **Brokered secrets:** a placeholder in the machine, with a per-host egress proxy substituting the real value on requests to allowlisted hosts, so agents can use keys they never see. v1 delivers env and file secrets with output scrubbing (§19.6).
- **SCIM provisioning** from identity providers; v1 uses invites.
- **Other git hosts:** GitHub Enterprise Server, GitLab, Gitea. v1 supports GitHub.com through the GitHub App; the integration interface stays generic.
- **Bring-your-own bucket per org.** One workspaces bucket per cluster in v1; the store abstraction and object layout already allow an org → store mapping later without format changes.
- **Offline LAN moves.** Moving a machine always needs the control plane (lease) and the key provider (keys), even when data goes directly between two hosts.
- **Egress gateway for live moves.** A machine's outbound TCP connections reset when it live-moves (§9.6), because the old host's NAT state stays behind. Keeping them needs an egress path that doesn't change host: a gateway the machine's traffic leaves through, or NAT state moved along with the machine.
- **Witness nodes.** Control planes are 1, 3 or 5 full nodes; no etcd-only tie-breaker role.
- **Workload identity for CI** (§18.4): a GitHub Actions job makes a throwaway key and trades an OIDC token whose audience names the cluster and that key for an hour-long enrollment, matched against a service account's bindings (immutable repository and owner IDs; a `ref` or `environment` for write scopes; never a claim a fork's pull request can satisfy). Until then CI stores an API key in `ANASTRO_KEY`. GitLab can't put a key generated at run time in its token's audience, so it would come later, if at all.
- **Stable system user IDs.** The image's root and `/etc` are a tmpfs and `userborn` allocates system users' IDs at each boot, in name order, so a release that adds a user moves every later one's ID. Units with a `StateDirectory` are re-owned by systemd, and `objects-prepare` re-owns Garage's directory, but IDs should be pinned (or `userborn`'s files kept on `/var`) so data never changes hands across releases.
- **`anastroctl proxy`**: the cluster API on `localhost` over iroh, as a device or an API key, for clients that speak only HTTP (`curl` scripts, generated OpenAPI clients, Terraform). It must require a random local bearer it generates and an exact `Host`, since any local process or a DNS-rebinding page can reach `localhost`. Until something needs it, scripts call `anastroctl api`.
- **Remote MCP server, as an option.** Anastro's MCP server is reached only from a device over iroh (§18.2), so hosted MCP clients (claude.ai, ChatGPT, cloud agents) can't use it. It should come back behind a flag, off by default, for clusters used only for their machines (a self-hostable sandbox platform), where hosted agents are the main client: Streamable HTTP `/mcp` on its own public hostname, Anastro as the OAuth authorization server (PKCE, client registration), grants narrowed to projects and tools, and consent approved from a device, since there may be no web UI to sign in to. Cloudflare would then see those tool calls and results in plaintext, which the option must say.
- **Per-platform layers** (§13.16) and **FSKit** (§13.15).
