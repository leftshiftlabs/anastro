---
title: Known limitations
description: Current gaps, rough edges, and workarounds in Anastro today.
sidebar:
  order: 6
---

Anastro is early software. Here are the gaps you're most likely to hit today, before you bump into
them yourself. For the full roadmap, see
[Known limitations and deferred work](https://github.com/leftshiftlabs/anastro/blob/main/docs/spec.md#21-known-limitations-and-deferred-work)
in the spec.

## Installing and operating clusters

| Limitation | Workaround today |
|---|---|
| **No prebuilt releases** (no OCI registry or cosign signatures) | Build images and releases from the Nix flake, sign releases with `anastroctl cluster release sign <dir>`, and roll out via `anastroctl cluster upgrade --url … --version …`. |
| **No public HTTPS UI or API** (iroh only by design) | Open the UI with `anastroctl ui` or the desktop/iPhone app. The optional [Cloudflare Tunnel](/operate/networking/#cloudflare-tunnel) only serves webhooks, redirects, and relays. |
| **Production images require your own Secure Boot keys** | Follow [Build images](/operate/build-images/) with the local signer; use `dev-node-*` targets only for local VM tests. |
| **TPM 2.0 required, with no `/var` recovery key** | If a TPM replacement or firmware/dbx update breaks unsealing, reinstall the node and let it rejoin from peers or backups. |
| **Some config keys are accepted but unused** (`[network.wireguard]`, automatic-upgrade settings, `[secrets] unseal`, `node.storage.postgres_disk`, `node.worker.warm_pools`) | Each one is marked "Not used yet" in [Configuration](/reference/configuration/). |
| **Control planes must be 1, 3, or 5 full nodes** | No witness (`etcd`-only) role; even counts are rejected. |

## Machines and workspaces

- **Live moves reset outbound TCP connections.** The old host's NAT table doesn't migrate, so
  long-lived outbound sockets reset while commands and terminals keep running (clients like `git`
  and package managers retry automatically).
- **Hardware checks still pending on specialized paths.** Apple Silicon Tart workers, Linux VFIO
  GPU/USB passthrough, macOS kernel NFS/FSEvents mounts, and live S3-fleet runs are built and
  unit/contract tested, but still have physical hardware verification left—see
  [Dedicated worker capabilities](/operate/hosts/#dedicated-worker-capabilities).
- **Mac and device-backed machines can't live-move or save VM memory.** GPU machines require a Nix
  guest image with drivers; USB passthrough assigns whole PCI controllers rather than single USB
  devices.
- **Package firewall scope.** Covers npm, PyPI, crates.io, Go, RubyGems, and Maven Central on Linux
  workers only (macOS workers and other registries like NuGet, Packagist, or Google Maven pass
  through unchecked). Docker builds inside a machine need `/etc/ssl/certs/ca-certificates.crt`
  mounted to trust the machine's registry CA ([What can break](/operate/package-firewall/#what-can-break)).
- **Graceful moves only carry `/workspace`.** Tools installed on a machine's private disk stay on
  the old host.
- **Workstation mounts require S3 or R2** (not a node-local store). Writable takeover stops the
  machine and waits for a Portable checkpoint; interrupted mounts must finish recovery from the
  same workstation's journal.
- **Postgres data directories in workspaces aren't cross-arch portable.** Moving or forking a
  machine holding a Postgres data dir across CPU architectures or OSes can silently corrupt indexes.
- **Extended attributes (`xattr`) cap at 64 KiB** per value (`E2BIG` above that).
- **One workspaces store per cluster**—orgs can't bring their own bucket.
- **Worker removal waits for durable workspace state.** Drain the host and clear leases first;
  stopped DWFS machines can only detach once their latest checkpoint is Portable. Removing a
  converged worker keeps its control-plane membership ([Remove a worker](/operate/hosts/#remove-a-worker)).

## Secrets and integrations

- **Streaming terminal scrubbing can miss split chunks.** Command output is scrubbed in full, but
  live terminals scrub chunk-by-chunk; secrets shorter than 6 bytes aren't scrubbed anywhere.
- **No placeholder secret brokering.** Machines receive the real secret values rather than
  proxy-swapped placeholders.
- **GitHub.com only** (no GitHub Enterprise Server, GitLab, or Gitea).
- **Signed GitHub API commits support regular files only.** Use unsigned `git commit` for
  executables, symlinks, submodules, or mode changes, and push the branch before your first signed
  API commit.
- **PR stacks don't rebase or force-push.** Anastro enforces merge order and retargets the next PR's
  base branch; you handle rebases yourself.
- **Built-in key provider only** (no external KMS, OpenBao, or customer-managed keys).

## Users, models, and MCP

- **No email delivery for invites**—copy and send invite links yourself.
- **No SSO or self-service recovery codes.** No OIDC/SAML/SCIM yet; losing every device requires a
  cluster admin recovery link (`anastroctl org member recover <user>`).
- **No remote MCP server.** MCP clients connect locally via `anastroctl mcp serve`, so cloud-hosted
  clients (claude.ai, ChatGPT) can't connect yet.
- **Connector form/sampling limits.** URL-mode elicitation and image/audio sampling aren't
  supported; elicitation forms accept flat primitive/enum fields only.
- **No automatic fallback on model usage limits.** Switch models manually or enable auto-resume at
  the provider's reset time. AWS Bedrock, Google Vertex, and per-thread budgets aren't built yet.
- **Audit logs aren't exported over OTLP.** Inspect them in **Ops → Audit** or via
  `anastroctl org audit` / `cluster audit`.

## Apps and tooling

- **No prebuilt desktop or iPhone downloads.** Build from source (iOS requires Xcode and your own
  Apple Developer signing).
- **`anastroctl api` supports `GET` only.** Use specific subcommands for mutations; a general local
  HTTP proxy (`anastroctl proxy`) is planned.
- **No CI OIDC workload identity yet.** Store an API key in `ANASTRO_KEY` for CI jobs.
