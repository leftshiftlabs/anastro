---
title: Requirements
description: The hardware, network and tools you need to install an Anastro node.
sidebar:
  order: 3
---

## Nodes

Each node is a whole machine (bare metal, or a VM) that Anastro takes over. Its install disk is
erased.

| | Requirement |
|---|---|
| Architecture | x86_64 or aarch64 |
| Firmware | UEFI. Secure Boot with your own keys is required for production; explicit development images can run without it |
| TPM | TPM 2.0. The node's data partition is encrypted with a key sealed to it; a machine without a TPM can't be installed |
| Virtualization | `/dev/kvm`, for a node that runs machines (the `worker` role). In a VM, turn on nested virtualization |
| Memory | Enough for Postgres, the control plane and the machines you want to run. A worker's machine cap plus Postgres's share must leave at least 2 GiB for the OS |
| Disks | One install disk. For a node that runs machines, a second disk for their files is recommended, and required on multi-node clusters |
| Network | A LAN address that your workstation can reach over UDP (port 7444), or a relay it can reach |

A virtual machine works well for a first try: in Proxmox, for example, use OVMF (UEFI), add a TPM
state disk, and set the CPU type to `host` so the node gets `/dev/kvm`.

Clusters have 1, 3 or 5 control-plane nodes; even numbers are refused. You can add worker-only
nodes to any of them. Dedicated Apple Silicon macOS workers use a separate nix-darwin module
and Tart VMs, rather than the node OS image. Linux GPU and USB-controller assignments require
dedicated workers with IOMMU isolation and devices already bound to VFIO.
See [Hosts](/operate/hosts/#dedicated-worker-capabilities).

## Your workstation

- **Nix**, with flakes, to build the node image. Building needs a Linux builder for the node's
  architecture: on macOS, nix-darwin's `nix.linux-builder` builds aarch64 images; build x86_64
  images on an x86_64 Linux machine.
- **anastroctl**, the CLI, built from the repository (see the [quickstart](/start/quickstart/)).
  It runs on macOS and Linux.
- **git**, for the config repository.

## Optional

| For | You need |
|---|---|
| Backups | An S3-compatible bucket, such as Cloudflare R2 |
| Workspaces that survive losing a node | An S3-compatible bucket for workspaces (a single node can keep them on its own disk) |
| Models | A ChatGPT or Claude subscription, or an OpenAI or Anthropic API key |
| Git access for agents | A GitHub App you create for the cluster |
| Project secrets | A 1Password service account |

:::note[Not yet]
Nodes don't serve the web UI to other machines yet: you open it with `anastroctl ui` from a
workstation or the desktop app. The optional Cloudflare Tunnel carries GitHub's webhooks and
relays, not the UI.
:::

## Next

[Quickstart](/start/quickstart/): install a single node.
