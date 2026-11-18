---
title: Known limitations
description: What Anastro doesn't do yet, and the rough edges you may hit today.
sidebar:
  order: 6
---

Anastro is young. This page lists the limitations you're most likely to run into, so you don't
have to find them yourself. The spec's
[known limitations and deferred work](https://github.com/leftshiftlabs/anastro/blob/main/docs/spec.md#21-known-limitations-and-deferred-work)
has the long-term list, and each spec section ends with what's built so far.

## Getting a cluster running

| Limitation | What to do meanwhile |
| --- | --- |
| **No published releases.** There are no prebuilt images, no OCI registry and no cosign signatures. | Build the image and its releases from the flake, and sign releases with `anastroctl cluster release sign <dir>`. `anastroctl cluster upgrade` takes the release's `--url` and `--version`. |
| **No public web UI or API.** By design, they're reached over iroh only; the [Cloudflare Tunnel](/operate/networking/#cloudflare-tunnel) carries webhooks, redirects and relays. | Use `anastroctl ui` or the desktop app for the web UI. |
| **Production images require your own signing keys.** Plain production flake outputs fail evaluation without public Secure Boot keys. | Follow [Build images](/operate/build-images/) and use the external signer. Use explicitly named development outputs only for local experiments. |
| **Nodes need a TPM.** `/var` is sealed by the TPM, with no recovery key. | A node whose TPM won't unseal (new TPM, firmware or dbx update) is reinstalled and rejoins. |
| **Some config keys do nothing yet.** `[network.wireguard]`, automatic-upgrade settings, `[secrets] unseal`, `node.storage.postgres_disk`, `node.worker.warm_pools` and a few others are accepted and ignored. | [Configuration](/reference/configuration/) marks each one "Not used yet". |
| **Control planes are 1, 3 or 5 full nodes.** There's no witness (etcd-only) role, and even counts are rejected. | |

## Machines and workspaces

- **Live moves reset a machine's outbound TCP connections.** The old host's NAT state doesn't
  move with it. Running commands and terminals carry on; clients that retry (git, package
  managers, model APIs) recover on their own.
- **Specialized workers have hardware verification gates.** Apple Silicon Tart workers and
  dedicated Linux VFIO GPU/USB-controller assignments are implemented. Physical Tart/Softnet,
  kernel NFS/FSEvents, GPU/USB/KVM and live S3-fleet checks remain outstanding in the lifecycle
  validation notes. See [Hosts](/operate/hosts/#dedicated-worker-capabilities).
- **Mac and device-backed machines cannot live-move or save VM memory.** GPU requests need a
  Nix image with drivers; USB assigns whole isolated PCI controllers, not individual host paths.
- **The package firewall covers npm, PyPI, crates.io, Go, RubyGems and Maven Central on Linux
  workers only.** macOS machines, and other registries (NuGet, Packagist, Google's Maven, the
  Gradle plugin portal), reach theirs unchecked. It catches malware
  OSV knows about; the cooldown narrows the gap for the rest, without closing it. Programs with
  their own certificate list, such as Docker builds inside a machine, fail TLS on the registry
  hosts. See [Package firewall](/operate/package-firewall/#what-can-break).
- **Only the workspace moves with a graceful restart on another host.** Tools and data on the
  old machine's private disk do not follow it. Keep durable work in the workspace.
- **Workstation mounts need S3 or R2.** A node-local workspace store is inaccessible to them.
  Writable takeover stops the machine and waits for a Portable checkpoint. An interrupted
  writer may need recovery on the workstation that owns its journal.
- **Postgres data directories in a workspace aren't portable** across CPU architectures or
  operating systems. Forking or moving such a machine to a host of another architecture can
  corrupt its indexes silently, and Anastro doesn't detect it yet.
- **Extended attributes are capped at 64 KiB per value.** Larger ones fail with `E2BIG`.
- **One workspaces bucket per cluster.** Orgs can't bring their own bucket.

## Secrets and credentials

- **Terminal output is scrubbed chunk by chunk** so typing stays live: a secret value split across
  two reads can get through there. Command output is scrubbed in full. Values shorter than 6
  bytes aren't scrubbed anywhere.
- **No brokered secrets.** Agents see the values they're given; the egress proxy doesn't swap in
  a real value for a placeholder.
- **GitHub.com only.** No GitHub Enterprise Server, GitLab or Gitea.
- **The key provider is built in.** No cloud KMS, OpenBao or customer-owned keys.

## Users and access

- **Invite links aren't emailed.** The inviter is shown the link to send.
- **No self-service recovery codes.** A user who loses every device needs a recovery
  link from a cluster admin (`anastroctl org member recover <user>`).
- **No single sign-on.** No OIDC, SAML or SCIM: people join by invite and sign in with devices.
- **No remote MCP server.** MCP clients reach Anastro only through `anastroctl mcp serve` on a
  signed-in device, so hosted clients (claude.ai, ChatGPT, cloud agents) can't use it. A public
  HTTPS endpoint with OAuth is planned as an option, off by default.
- **Connectors' limits.** Remote-server URL elicitation and image/audio sampling are
  unsupported; forms accept a bounded set of flat field schemas.
- **Audit events aren't exported over OTLP.** Read them in Ops → Audit or with
  `anastroctl org audit`.
- **Worker removal is guarded by durable workspace state.** Drain the host and release its
  leases first. Stopped DWFS machines can detach only after their checkpoints are Portable.
  [Host removal](/operate/hosts/#remove-a-worker) does not remove control-plane membership.

## GitHub and model accounts

- **Signed API commits support regular files.** Use unsigned Git commits for executable files,
  symlinks, submodules or mode changes. Push the branch before the first signed API commit.
- **PR stacks do not rebase branches.** Anastro records dependencies, enforces merge order and
  retargets the next layer; it does not rebase or force-push a stack for you.
- **Usage recovery does not automatically switch to a paid account.** Choose another model
  yourself or enable resumption at the reported reset time. Thread budgets and Bedrock/Vertex
  accounts are not implemented.

## Apps

- **No published desktop or iPhone downloads.** Build from source. iOS installation needs Xcode
  and your own Apple signing setup. Pairing still requires network access to a node or relay.

## Tools

- **`anastroctl api` only sends `GET`.** Use the command for an operation. There's no HTTP API to
  send other requests to; a local proxy for HTTP clients is planned (`anastroctl proxy`).
- **No workload identity for CI yet.** A CI job stores an API key in `ANASTRO_KEY`; trading GitHub
  Actions' OIDC token for a short-lived key is planned.
