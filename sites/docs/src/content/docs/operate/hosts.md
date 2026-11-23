---
title: Hosts
description: Run machines on converged and worker-only nodes, cap what they take, and drain or rebalance hosts without stopping machines.
sidebar:
  order: 9
---

A **host** runs machines. Linux hosts use the `worker` role, either on a converged node that also
runs the control plane, or on a worker-only node. Dedicated Apple Silicon hosts run macOS VMs
through Tart. This page covers host setup, capabilities, draining and removal.

## Configure a host

```toml
# nodes/w1.toml
[node]
name         = "w1"
roles        = ["worker"]              # or ["controlplane", "worker"]
install_disk = "/dev/disk/by-id/nvme-…"

[node.worker]
max_cpu    = "90%"                     # a share, or a number of CPUs
max_memory = "85%"                     # a share, or an amount such as "48GiB"
vm_disk    = "/dev/disk/by-id/nvme-…"  # machines' disks and saved state
taints     = ["gpu:dedicated"]         # optional
```

| Key | Meaning |
|---|---|
| `max_cpu`, `max_memory` | What machines may use, together. They also cap `workloads.slice`, which machines run in. Unset, machines may use whatever Postgres and the OS's 2 GiB leave |
| `vm_disk` | A disk for machines, formatted if it has no filesystem. Without it, machines use a file of half the node's disk. Required on converged nodes in multi-node clusters |
| `taints` | Machines land here only if they tolerate every taint |

The node must have `/dev/kvm`, and `max_memory` plus Postgres's share of memory must leave 2 GiB for
the OS; the node refuses a config that breaks either. Changing `[node.worker]` applies live: the
host agent restarts, and its machines keep running.

## Add a worker-only node

1. Write `nodes/w1.toml` as above. Set `[node.iroh] relay_url` to one of the control-plane nodes'
   relays, so the worker can reach the control plane when it can't connect directly.
2. Boot it from the installer and run `anastroctl cluster apply -n w1 --maintenance <ticket>`.
3. Add its printed entry to your client file, then apply every node:

   ```sh
   anastroctl cluster apply
   ```

   Each control-plane node's config names the workers' endpoints, which is how they accept the
   worker. The worker's host agent then registers, and `anastroctl cluster host list` shows it.

A worker-only node runs no Postgres or API and admits only your operator key: reach its node API
with `--as-operator`, for example `anastroctl node status -n w1 --as-operator`.

## Dedicated worker capabilities

Machines can require named worker capabilities. The scheduler places them only on hosts that
advertise every required capability. Projects can set [defaults](/using/environments/#project-defaults),
and a machine can override them at creation.

### Linux GPU and USB controllers

Device assignments require a dedicated Linux worker, not a converged node. Enable IOMMU in the
firmware and host, bind devices to `vfio-pci` before starting the host agent, and map each
capability to its PCI sysfs path:

```toml
[node.worker.devices]
"gpu:cuda" = "/sys/bus/pci/devices/0000:01:00.0"
"usb:lab" = "/sys/bus/pci/devices/0000:02:00.0"
```

Use paths discovered on your host, not these example addresses. Every member of an IOMMU group
must be included and bound to VFIO. USB assigns a whole PCI controller; `/dev/bus/usb` device
paths are refused. Devices stay reserved exclusively, including while a failed machine awaits
retry. GPU requests require a Nix guest image with suitable drivers.

GPU and USB capabilities must come from `devices`, rather than merely being listed in
`node.worker.capabilities`. Device-backed machines cannot live-move or save VM memory for a
host restart. Test with the actual device and guest driver before relying on it.

### Apple Silicon macOS workers

The flake exports `darwinModules.worker`, implemented in `nix/macos/worker.nix`. Configure
`services.anastro-tart-worker` on a dedicated Apple Silicon host with:

- the native `anastrod` package, a provisioned local Tart image and a node name;
- a node key pinned in the cluster's signed config, and a `controlPlaneFile` containing a JSON
  `ControlPlaneNode` array;
- an SSH identity and pinned guest host key under alias `anastro-tart-guest`;
- capabilities such as `xcode` or `ios-simulator`, matching the tools installed in the image.

Use `nix/macos/guest.nix` to provision the base image. It installs a root-owned workspace daemon,
a non-admin command agent and git helpers. The worker requires Tart built with Softnet enabled
and isolated networking; the module supplies that build. Unlike the Linux node appliance, this
worker needs host and guest provisioning, including guest SSH for the VM control connection.

Workspaces mount through loopback NFS inside the guest. Shutdown checkpoints and hands over the
workspace before stopping the VM; failed handovers keep the clone for recovery. Mac VMs do not
support passthrough, live migration or saved VM memory. Native daemon and contract tests pass,
but real Tart/Softnet boots, kernel NFS and FSEvents still need hardware verification. See the
[integration notes](https://github.com/leftshiftlabs/anastro/blob/main/docs/machine-lifecycle-validation.md).

## Where machines go

Of the hosts a machine fits on (its tolerations, and each host's caps), the scheduler prefers
dedicated workers, then hosts that already have its environment, then the host with the most memory
left. Converged nodes carry `controlplane:trusted-only` while the cluster has a dedicated worker;
a machine lands on one only if it's created with `--toleration controlplane:trusted-only`.

## Cordon, drain and rebalance

```sh
anastroctl cluster host list                  # hosts, their state, and what their machines take
anastroctl cluster host cordon w1             # no new machine lands on w1
anastroctl cluster host uncordon w1
anastroctl cluster host drain w1              # cordon, then move every machine off, live
anastroctl cluster host rebalance             # even out hosts with live moves
```

A **drain** keeps each machine running on the host until another host has room for it, then
live-moves it there, a few at a time. A machine that can't live-move holds the drain; nothing is
stopped unless you allow it.

| Flag | Effect |
|---|---|
| `--graceful` | Move machines by checkpointing, stopping and starting them elsewhere |
| `--allow-stop` | A machine that can't live-move moves gracefully; one no host has room for is stopped, and resumes on next use |
| `--no-wait` | Return once the moves are asked for |
| `--timeout <seconds>` | How long to wait (default 1800) |

`anastroctl cluster apply --reboot`, `upgrade` and `reset` drain each node the same way before it reboots,
and uncordon it once it's back. Their drains follow `[machines.drain]`:

```toml
[machines.drain]
parallel       = 2        # live moves at a time per host
max_pause      = "1s"     # longest a machine may pause in a live move
timeout        = "30m"    # the rollout stops if the node still runs machines then
on_no_capacity = "wait"   # or "stop": stop what doesn't fit
rebalance      = true     # after a rollout, even out the hosts
```

A cluster's only host has nowhere to move machines: across a reboot, each running machine is paused
and saved to `vm_disk`, and resumes where it was. A machine without a workspace can't move and holds
the drain.

## Remove a worker

Drain it, then remove its enrollment as a cluster admin:

```sh
anastroctl cluster host drain w1
anastroctl cluster host remove w1
```

Removal refuses active machines, moves involving the host, and unexpired filesystem leases.
Stop the runner and wait for lease release or expiry. If stopped machines have DWFS workspaces,
`remove w1 --detach-stopped` permits them to resume elsewhere once their head checkpoints are portable.
Unuploaded checkpoints block removal even after their leases expire. Machines whose files exist only on
the host's local disks must be preserved or deliberately destroyed before removal.

The host's filesystem grants and agent enrollment are revoked. Old signed config cannot register
it again until `anastroctl cluster host admit w1`. A converged node keeps its control-plane,
Postgres and etcd membership. Fleet offers the same actions, and requires the node name before removal.

## What a live move keeps

| | Across a live move |
|---|---|
| Processes, memory, open files | Kept: the machine pauses briefly, at most `max_pause` |
| A running command, terminals | Kept: they carry on from the new host |
| The machine's address, inbound traffic | Kept |
| The workspace | Kept, with the paths kept out of snapshots (`node_modules/`, `target/`, …) |
| Workspace files deleted while still open | Lost: the process holding one gets errors reading it after the move |
| The machine's own outbound TCP connections | Reset. Clients that retry (git, package managers) carry on |

Machines move only between hosts with the same CPU model, features and architecture (a **migration
group**), and never to a host with an older Cloud Hypervisor than their own.

:::note[Not yet]
Restoring saved machines across an upgrade that changes the guest image or Cloud Hypervisor.
They boot again from their disk and last checkpoint instead. Mac and device-backed machines
cannot use live moves or saved VM state.
:::

## Next

[Networking](/operate/networking/).
