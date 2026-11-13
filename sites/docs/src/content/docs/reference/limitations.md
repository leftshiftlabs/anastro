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
| **No public HTTPS endpoint.** Cloudflare Tunnel isn't built: the image runs no `cloudflared`, and `apid` listens on loopback only. | Use `anastroctl ui` for the web UI, or put your own ingress in front of `apid`. `anastroctl login` and `anastroctl cluster recover` need an HTTPS API. |
| **The first admin can't be set on installed hardware.** `apid` makes the device named in `/var/lib/anastro-bootstrap/admin` the first admin, but only root on the node can write that file, and the image has no shell or SSH. `anastroctl cluster bootstrap` doesn't create a first admin yet. | The dev clusters and VM tests write the file for you. On an installed cluster, the node API works with `anastroctl --as-operator`; the cluster API's user features need a first admin. |
| **Nodes need a TPM.** `/var` is sealed by the TPM, with no recovery key. | A node whose TPM won't unseal (new TPM, firmware or dbx update) is reinstalled and rejoins. |
| **Some config keys do nothing yet.** `[cloudflare]`, `[network.wireguard]`, `[upgrade]`, `[secrets] unseal`, `node.storage.postgres_disk`, `node.worker.warm_pools` and a few others are accepted and ignored. | [Configuration](/reference/configuration/) marks each one "Not used yet". |
| **Control planes are 1, 3 or 5 full nodes.** There's no witness (etcd-only) role, and even counts are rejected. | |

## Machines and workspaces

- **Live moves reset a machine's outbound TCP connections.** The old host's NAT state doesn't
  move with it. Running commands and terminals carry on; clients that retry (git, package
  managers, model APIs) recover on their own.
- **Linux microVMs only.** Mac hosts aren't built, and the guest image has only been booted on
  aarch64 so far.
- **No GPU or USB passthrough.**
- **Postgres data directories in a workspace aren't portable** across CPU architectures or
  operating systems. Forking or moving such a machine to a host of another architecture can
  corrupt its indexes silently, and Anastro doesn't detect it yet.
- **Extended attributes are capped at 64 KiB per value.** Larger ones fail with `E2BIG`.
- **One workspaces bucket per cluster.** Orgs can't bring their own bucket.

## Secrets and credentials

- **Project secrets don't reach terminals' environment**, only commands'.
- **Terminal output is scrubbed chunk by chunk** so typing stays live: a secret value split across
  two reads can get through there. Command output is scrubbed in full. Values shorter than 6
  bytes aren't scrubbed anywhere.
- **No brokered secrets.** Agents see the values they're given; there's no egress proxy that
  swaps in a real value for a placeholder.
- **`gh` isn't wired to the git credential helper**; `git` is.
- **GitHub.com only.** No GitHub Enterprise Server, GitLab or Gitea.
- **The key provider is built in.** No cloud KMS, OpenBao or customer-owned keys.

## Users and access

- **Invite links aren't emailed.** The inviter is shown the link to send.
- **No self-service recovery codes.** A user who loses every passkey and device needs a recovery
  link from an org owner or cluster admin (`anastroctl org member recover <user>`).
- **No SCIM provisioning.** Use invites, or OIDC auto-provisioning.
- **No MCP OAuth.** Remote MCP clients can't sign in to Anastro yet.
- **No audit view in the web UI**, and audit events aren't exported over OTLP. Read them with
  `anastroctl org audit`.
- **Hosts can't be removed.** There's no command or API for it, and a host's endpoint stays
  enrolled while its record exists. Cordon and drain one to stop using it.

## Tools

- **`anastroctl api` only sends `GET`.** Use the command for an operation, or an API token over
  HTTP.
