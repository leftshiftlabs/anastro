---
title: Architecture for contributors
description: The services on a node, how a request travels through them, where the code for each lives, and how to read the spec.
sidebar:
  order: 4
---

A short map of the system, so you know where to look. The design in full is in
[`docs/spec.md`](https://github.com/leftshiftlabs/anastro/blob/main/docs/spec.md).

## Services on a node

Everything we write in Rust is one binary, `anastrod`, whose roles each run as their own systemd
unit (`crates/anastrod/src/main.rs` dispatches them). `machined` decides which a node runs, from
its config.

| Service | Does | Where it runs | Code |
| --- | --- | --- | --- |
| `machined` | Owns the node's iroh endpoint and serves the node API; stores the signed config, renders every other service's settings into `/run/anastro`, starts what the node needs and keeps it that way; upgrades, backups, unseal | Every node | `crates/anastrod/src/machined.rs`, `crates/api/src/node` |
| `apid` | The cluster API, `dwfs/1`, the inference gateway and the embedded web UI; follows enrolled endpoints from Postgres | Control-plane nodes, active-active | `crates/anastrod/src/apid.rs`, `crates/api/src/cluster`, `crates/api/src/auth` |
| `schedd` | Places machines on hosts, runs the reconcilers, idle spin-down, workspace GC and repacking | Control-plane nodes; one leads, by a Postgres advisory lock | `crates/anastrod/src/schedd.rs`, `crates/scheduler`, `crates/dwfs-control` |
| `secretd` | Holds the cluster KEK and serves the cluster secret store on a local socket | Control-plane nodes with the KEK | `crates/secretd` |
| `keyd` | The built-in workspace key provider | Control-plane nodes, with the filesystem on | `crates/keyd` |
| `opd` | Reads and saves project secrets in 1Password, for `apid` only | Control-plane nodes, with 1Password on | `crates/integrations` |
| `relay` | An iroh relay for enrolled endpoints | Control-plane nodes, with `iroh.run_relay` | `crates/anastrod/src/relay.rs`, `crates/iroh-transport` |
| `hostagent` | Runs machines as Cloud Hypervisor microVMs | Nodes with the `worker` role | `crates/hostagent` |
| `dwfsd` | Mounts machines' workspaces with FUSE | Nodes with the `worker` role, with the filesystem on | `crates/dwfsd`, `crates/dwfs-engine`, `crates/dwfs-frontends` |
| `anastro-agents` | The Pi Durable sidecar (TypeScript) that runs threads, claimed through Postgres leases | Control-plane nodes, with `[pidurable]` on | `agents/` |

Alongside them, pinned third-party components: PostgreSQL (with Patroni and etcd in HA mode),
WAL-G for backups, Cloud Hypervisor and virtiofsd for machines. Inside each machine,
`anastro-guest` (`crates/guest`) is the agent the host agent talks to.

## How a request travels

**From `anastroctl`.** The CLI dials a node's iroh endpoint (UDP 7444) as your device key.
`machined` owns that endpoint: it drops peers that aren't enrolled right after the handshake,
serves `anastro/node/1` itself, and passes `anastro/api/1` streams to `apid` over a Unix socket,
prefixed with the peer's endpoint ID. Each stream is one HTTP/1.1 connection into the same axum
router `apid` serves over HTTP. The auth gate turns the endpoint ID into a principal, resolves the
resource to its org and project, and asks Cedar; then the handler runs against Postgres.

**From a browser.** `anastroctl ui` listens on loopback and forwards each request over iroh as
your device, so the browser takes the same path. A browser reaching `apid`'s HTTP listener
directly signs in with a web session instead.

**To a machine.** `apid` has no iroh endpoint of its own. To run a command, it asks `machined`
over a local socket to dial the machine's host agent (`anastro/host/1`), and the host agent passes
the command to the guest agent over vsock. Host agents keep a stream open to the control plane
(`anastro/agent/1`): they heartbeat every 5 seconds with what runs, and get back the whole set of
machines they should run.

**Threads.** `apid` hands threads to the agents sidecar on its own node over loopback; the
sidecar calls back into the cluster API for the thread's tools, and its model calls go through the
inference gateway.

**Config.** `anastroctl cluster apply` signs each node's config and sends it to the node API. `machined`
checks the signature, keeps the config on `/var`, renders the services' settings, and restarts
only what reads a changed field. Every 10 seconds it checks the node against the config again.

## A node's life

The image carries no cluster config. A node without one is in **maintenance mode**: it prints a
ticket on its console and takes a first config signed by an operator key that config lists,
over the network (`anastroctl cluster apply -n <node> --maintenance <ticket>`) or from a read-only disk
labeled `ANASTROCFG` (`anastroctl cluster config sign`). Booted from the installer, it first installs the
image to the config's `node.install_disk` and reboots into it, keeping its key.

The flake builds the image per architecture as
`.#nixosConfigurations.node-<arch>.config.system.build.{image,installer,iso,release}`; see
[Build images](/operate/build-images/).

A node whose config needs secrets it doesn't hold starts **sealed**, serving only the node API,
until `anastroctl cluster unseal` (or a peer) sends them. Later configs go through `anastroctl cluster apply`,
signed by a key in the running config's `cluster.operator_keys`. Those keys are also admins of
the node API whatever state Postgres is in (`anastroctl --as-operator`), which is how you reach a
node before anyone has logged in. The node keeps its config in
`/var/lib/anastro-node/config.json`.

The test and dev clusters take each route: the `single` VM test installs over the network onto
an empty disk, the `iso` test from the ISO, the `ha` test from `ANASTROCFG` disks, and the dev
clusters from a signed seed file (`ANASTRO_CONFIG_SEED`). See
[Local clusters](/contributing/local-clusters/) and [Testing](/contributing/testing/).

## Reading the spec

[`docs/spec.md`](https://github.com/leftshiftlabs/anastro/blob/main/docs/spec.md) describes the
design, including parts that aren't built. Most sections end with notes that say where the code
stands:

- **What's built so far:** what exists today and how it works, often down to the endpoints,
  tables and tests. Trust these over the design text above them when the two differ.
- **Not yet:** the parts of the section's design that don't exist.

When a change alters what's built, update the matching note in the same change. The user docs
cover only what's built, so they follow those notes too.
