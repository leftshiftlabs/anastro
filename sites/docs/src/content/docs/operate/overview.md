---
title: Cluster overview
description: The shapes an Anastro cluster can take, what runs on each node, and what each shape survives.
sidebar:
  order: 1
---

This section is for whoever installs and runs a cluster. This page covers how big it can be, which
roles a node can have, and what each node runs. To install a single node first, follow the
[quickstart](/start/quickstart/).

## Cluster shapes

A cluster has **1, 3 or 5 control-plane nodes**. Validation refuses an even number. Any of them can
also have the `worker` role, so it runs machines too (a **converged** node), and you can add
**worker-only nodes** that run machines and nothing else.

| Control-plane nodes | Postgres | etcd | Survives |
|---|---|---|---|
| 1 | One instance, no Patroni | Not started | Nothing: rely on [backups](/operate/backups/) |
| 3 | Patroni: a primary and 2 replicas, each commit waits for a replica | 3 members | 1 node failing |
| 5 | As above, 4 replicas | 5 members | 2 nodes failing |

The control-plane count is fixed when you create the cluster: `cluster.control_plane` and
`postgres.mode` can't change on a running cluster. Worker-only nodes can be added at any time.

Common shapes:

- **One converged node.** Control plane, Postgres and machines on one box. Good for a first cluster
  or a personal one. The [quickstart](/start/quickstart/) installs this.
- **Three converged nodes.** High availability without separate worker hardware.
- **Three or five control-plane nodes plus worker-only nodes.** Untrusted workloads run on the
  workers, away from the database and keys.

```text
          anastroctl, anastroctl ui           (your workstation, over iroh)
                       |
     +-----------------+-----------------+
     |                 |                 |
+----------+      +----------+      +----------+
|   cp1    |      |   cp2    |      |   cp3    |    control plane
| machined |      | machined |      | machined |    every node: node API, config, upgrades
| apid     |      | apid     |      | apid     |    every node: cluster API, web UI
| schedd   |      | schedd   |      | schedd   |    one leader schedules
| Patroni  |<---->| Patroni  |<---->| Patroni  |    Postgres primary + replicas
| etcd     |      | etcd     |      | etcd     |    (private network only)
+----------+      +----------+      +----------+
     ^                 ^                 ^
     +-------- iroh (agent protocol) ----+
                       |
          +------------+------------+
          |                         |
     +----------+              +----------+
     |    w1    |              |    w2    |       worker-only nodes
     | hostagent|              | hostagent|       microVMs and their workspaces
     | dwfsd    |              | dwfsd    |
     +----------+              +----------+
```

## What runs on a node

Every Linux cluster node runs the same OS image. Its config decides which services start.
Dedicated macOS workers use the [nix-darwin Tart module](/operate/hosts/#apple-silicon-macos-workers)
and a provisioned guest image instead.

| Service | Runs on | Does |
|---|---|---|
| `machined` | Every node | Applies config, starts services, upgrades, serves the node API |
| `apid` | Control plane | The cluster API, the web UI, the inference gateway |
| `schedd` | Control plane (one leads) | Places machines, workspace GC |
| `postgres` | Control plane | Plain Postgres on one node; Patroni with `etcd` on 3 or 5 |
| `agents` | Control plane, with `[pidurable] enabled` | Runs threads |
| `secretd` | Control plane, with the cluster secret store | Holds the key that encrypts stored secrets |
| `keyd` | Control plane, with `[filesystem] enabled` | Releases workspace keys to hosts |
| `opd` | Control plane, with 1Password on | Reads project secrets from 1Password |
| `op-sdk` | Control plane, with 1Password on and no Connect server | 1Password's SDK for `opd`, started on first use |
| `relay` | Control plane, with `iroh.run_relay` | The node's iroh relay |
| `hostagent` | Nodes with the `worker` role | Runs machines as Cloud Hypervisor microVMs |
| `dwfsd` | Nodes with the `worker` role and the filesystem on | Mounts machines' workspaces |

`anastroctl node services` lists what a node runs and each service's state. A worker-only node runs only
`machined`, `hostagent` and `dwfsd`: no Postgres, no API, no relay, and it holds none of the
cluster's secrets.

## Converged nodes

A converged node (`roles = ["controlplane", "worker"]`) keeps the control plane ahead of machines:

- Control-plane services run in `system.slice` with a higher CPU and I/O weight, and Postgres gets a
  memory reservation.
- Machines run in `workloads.slice`, capped by `node.worker.max_cpu` and `max_memory`.
- On a multi-node cluster, a converged node needs its own disk for machines (`node.worker.vm_disk`).
- While the cluster has dedicated workers, converged nodes carry the taint
  `controlplane:trusted-only` and take only machines that tolerate it. A cluster with no dedicated
  workers drops the taint.

:::caution
A VM escape on a converged node reaches the database and the keys in memory. Use converged nodes for
trusted workloads, and run untrusted ones on worker-only nodes.
:::

## How you manage it

You don't log in to nodes: the image has no SSH, no shell and no package manager. You keep the
cluster's config in a git repository and apply it with `anastroctl`, which reaches every node over
iroh. Each node has its own API, which keeps working while Postgres or `apid` is down.

## Next

- [Build images](/operate/build-images/): the installer, Secure Boot keys and releases.
- [The config repo](/operate/config-repo/): what goes in `anastro.toml` and the node files.
- [Install nodes](/operate/install-nodes/): from installer to a running cluster.
