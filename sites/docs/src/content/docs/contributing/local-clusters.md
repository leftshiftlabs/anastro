---
title: Local clusters
description: Boot multi-node Anastro clusters on your own machine, as QEMU VMs or as KVM-capable containers in Colima.
sidebar:
  order: 2
---

Two kinds of local cluster run the real node services on your machine. Both run the `anastrod`
you build from your checkout, so a Rust change is live in seconds without rebuilding an image.

| | VM cluster (`just cluster`) | KVM cluster (`just kvm-cluster`) |
| --- | --- | --- |
| Nodes | One NixOS VM per node of `nix/clusters/<name>`: `single` (1 node) or `ha` (3) | Three converged nodes, `cp1` to `cp3`, from `nix/kvm-cluster/repo` |
| Runs on | QEMU: Hypervisor.framework on macOS, KVM on Linux | Docker containers with `/dev/kvm`, in Colima on a Mac |
| Database | Postgres alone (`single`), or Patroni and etcd (`ha`) | Patroni and etcd across the three |
| Machines | No: the VMs have no `/dev/kvm` on a Mac | Yes, with workspaces on RustFS on `cp1` |
| Good for | Failover, backups, config apply, the node API | Threads and machines end to end, the web UI |

:::danger[Dev keys]
Both clusters use a publicly known operator key, age identity and Secure Boot keys (`nix/dev/`),
and the VM cluster allows passwordless root SSH from localhost. Use them for local work only, and
never trust those keys on a real cluster.
:::

## The VM cluster

You need an `aarch64-linux` builder on macOS (nix-darwin's `nix.linux-builder`), or KVM on Linux.

```sh
just cluster up ha       # or `up single`; `ha` is the default
just cluster status      # each node, its ports and apid's health
just ctl node status          # anastroctl over iroh to every node
```

| Command | Does |
| --- | --- |
| `just cluster up [name]` | Validate the config repo, build `anastrod` and `anastroctl`, boot the VMs, unseal them, and wait for `apid` |
| `just cluster status` | Each node, its ports and `apid`'s health |
| `just cluster deploy` | Rebuild `anastrod` and restart `machined`, `apid` and the relay on every node |
| `just cluster ssh <node> [cmd]` | A root shell on a node, or a command (`just cluster ssh cp1 patronictl list`) |
| `just cluster console <node>` | Follow a node's serial console |
| `just cluster crash <node>` | Hard-kill a node's VM, for failover testing |
| `just cluster start <node>` | Boot a stopped node again |
| `just cluster down` | Power off every VM, keeping its state |
| `just cluster destroy` | Power off and delete all state |

`just ctl <args>` runs `anastroctl` from source against the cluster, with its client file and
config repo (`nix/clusters/<name>`, unless `-C` or `ANASTRO_CONFIG_DIR` says otherwise). For
example:

```sh
just ctl whoami                 # this computer's device is the first admin
just ctl node services               # also: version, restart, logs -f, postgres status|switchover
just ctl cluster apply --dry-run        # edit the repo, then sign and apply it node by node
just ctl cluster backup status          # backup now|verify|restore -n <node> [--target-time …]
just ctl account device list           # approve another device: `anastroctl login` there,
                                # `just ctl account device approve '<join string>'` here
```

### Ports and addresses

Nodes are numbered in name order. Node *n* is `192.168.1.n` on the VMs' private network
(`192.168.1.0/24`), so its node file must use that address. On your computer:

| Port | Node *n*'s |
| --- | --- |
| `127.0.0.1:844n` TCP | `apid` HTTP: `/healthz`, `/api/docs`, the UI |
| `127.0.0.1:745n` UDP | iroh endpoint |
| `127.0.0.1:222n` TCP | SSH, as root without a password |

In the `ha` cluster each node also runs its own relay on `192.168.1.n:3340`, pinned as its home
relay. Your computer reaches the nodes directly; the `ha` VM test is what proves the relay-only
path.

### What `up` does

- Builds `anastrod` and `anastroctl` for `*-linux-musl` with `cargo zigbuild`, into `.data/dev`,
  which every VM mounts at `/anastro-dev` and runs from. It copies `web/dist` there too, if you've
  built the UI. Only changes under `nix/` rebuild the VM images.
- Signs each node's first config with the dev operator key into `.data/dev/seeds/<node>.json`;
  `machined` adopts it on first boot (`ANASTRO_CONFIG_SEED`). Later changes go through
  `just ctl cluster apply`.
- Makes this computer's device key (`anastroctl account device id`) the first cluster admin, through the
  bootstrap-admin file.
- Writes the client file, `.data/cluster/anastroconfig.toml`, from each node's endpoint ID, and
  the dev operator key to `.data/cluster/operator.key`, which `nix/clusters/*` trust.
- Unseals the nodes from `nix/clusters/<name>/secrets.age` with the dev age identity,
  `nix/dev/age.key`.

After a config change that references new secrets, add them and unseal before applying:

```sh
cargo run -p anastroctl -- --identity nix/dev/age.key -C nix/clusters/<name> secret set <path>
just ctl cluster unseal --identity nix/dev/age.key -C nix/clusters/<name>
```

State lives in `.data/cluster` (the VMs, consoles, client file, keys) and `.data/dev` (binaries,
seeds, UI). To add a cluster shape, add a config repo under `nix/clusters/`.

## The KVM cluster

You need Colima running a VM with `vmType: vz` and `nestedVirtualization: true`, so containers get
`/dev/kvm`, and the `aarch64-linux` builder for the node system.

```sh
just kvm-cluster up      # build, boot cp1..cp3 and unseal; run again to start stopped nodes
just kvm-cluster ui      # the web UI, signed in as this computer's device (the first admin)
```

| Command | Does |
| --- | --- |
| `just kvm-cluster up` | Build the binaries, the UI and the node system, boot the three containers, unseal them, wait for `apid` |
| `just kvm-cluster status` | Each node and `apid`'s health |
| `just kvm-cluster ui` | `anastroctl ui` against the cluster, on the fresh localhost origin it prints |
| `just kvm-cluster dev` | Vite on http://localhost:7482 against a node's `apid`: `web/src` hot-reloads. Sign in with `just kvm-cluster ctl account session approve <code>` |
| `just kvm-cluster ctl <args>` | `anastroctl` against the cluster (`ctl cluster host list` shows the three workers) |
| `just kvm-cluster deploy` | Rebuild `anastrod`, `anastroctl`, `web/dist` and the sidecar's sources, and restart every service using them; machines keep running |
| `just kvm-cluster shell <node> [cmd]` | A root shell on a node, or a command (`just kvm-cluster shell cp1 patronictl list`) |
| `just kvm-cluster crash <node>` | Kill a node's container |
| `just kvm-cluster start <node>` | Start a stopped node |
| `just kvm-cluster down` | Stop the nodes, keeping their state |
| `just kvm-cluster destroy` | Remove the nodes, their volumes and `.data/kvm-cluster` |

Colima forwards TCP to your computer but not UDP, so `anastroctl` reaches each node through the
relay it runs. Node *n*'s relay is on `127.0.0.1:335n` and its `apid` HTTP on `127.0.0.1:845n`.

State is in `.data/kvm-cluster` (client file, operator key, the shared binaries) and Docker
volumes: `anastro-kvm-nix` for the system's store, and a `/var/lib` volume per node. `up` after a
change under `nix/` boots each node anew on the new system and keeps its state. A node's config
changes reach a running cluster with `just kvm-cluster ctl cluster apply`; `up` only seeds first configs.

Each node fits one machine of the default size (4 GiB of memory, a 20 GiB disk). The nodes share
Colima's kernel, so Patroni's watchdog is off there, unlike on real nodes.
