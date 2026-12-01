---
title: Requirements
description: Hardware, network, and workstation tools needed to install an Anastro node.
sidebar:
  order: 3
---

## Nodes

Each Linux node is a dedicated machine (bare metal or VM) that Anastro owns completely. Its install
disk is wiped during installation.

| | Requirement |
|---|---|
| Architecture | `x86_64` or `aarch64` |
| Firmware | UEFI. Production requires Secure Boot: release images enroll the Anastro project's keys, or [build your own](/operate/build-images/) with yours. Unsigned dev images can run without it |
| TPM | TPM 2.0. The node seals its `/var` disk encryption key to the TPM—install fails without one |
| Virtualization | `/dev/kvm` on any node with the `worker` role (enable nested virtualization in VMs) |
| Memory | Enough for Postgres, the control plane, and your machines, leaving at least 2 GiB for the OS |
| Disks | One install disk. A second disk for machine files is recommended for workers, and required on multi-node converged nodes |
| Network | A LAN address reachable from your workstation over UDP 7444, or a reachable relay |

A VM is a great way to try Anastro first. In Proxmox, for instance, use OVMF (UEFI), attach a TPM
state disk, and set the CPU type to `host` so `/dev/kvm` is exposed.

Clusters need **1, 3, or 5** control-plane nodes; even counts are rejected. You can attach
worker-only nodes to any cluster size. GPU and USB passthrough requires dedicated workers with IOMMU
enabled and devices bound to VFIO. See
[Dedicated worker capabilities](/operate/hosts/#dedicated-worker-capabilities).

## Your workstation

- **`anastroctl`**, built from this repository (see the [quickstart](/start/quickstart/)). Runs on
  macOS and Linux.
- **`git`**, for your cluster's config repo.
- **Nix** with flakes enabled, if you want to [build your own node images](/operate/build-images/)
  (for your own Secure Boot keys or a customized image) or enter the repo's dev shell. Building node
  images also requires a Linux builder matching your nodes' architecture: on macOS,
  `nix-darwin`'s `nix.linux-builder` builds `aarch64` images; build `x86_64` images on an `x86_64`
  Linux machine. Clusters installed from published
  [GitHub Releases](https://github.com/leftshiftlabs/anastro/releases) don't need Nix to build
  images.

## Optional services

| If you want | You'll need |
|---|---|
| Backups | An S3-compatible bucket (such as Cloudflare R2) |
| Workspaces that survive node loss | An S3-compatible bucket (a single node can use its own disk, or a multi-node cluster can run built-in Garage) |
| Model access | A ChatGPT, Claude, or Antigravity plan, or an OpenAI / Anthropic API key |
| Git access inside machines | A GitHub App created for the cluster |
| Project secrets | A 1Password service account |

:::note[Not yet]
Nodes don't serve the web UI over public HTTPS. Open it with `anastroctl ui` or the desktop app.
The optional Cloudflare Tunnel only handles GitHub webhooks, OAuth redirects, and relays.
:::

## Next

[Quickstart](/start/quickstart/): install your first node.
