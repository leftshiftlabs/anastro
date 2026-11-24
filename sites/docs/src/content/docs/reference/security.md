---
title: Security model
description: What protects an Anastro cluster as built today, from the node image up to the agents' machines.
sidebar:
  order: 4
---

This page describes the protections Anastro has today, layer by layer. Where the design goes
further than what's built, a note says so. The full design is in the spec, starting at
[the OS image](https://github.com/leftshiftlabs/anastro/blob/main/docs/spec.md#3-the-os-image).

## The node image

Every node runs the same image, which holds no cluster config.

- **Read-only, verified system.** The Nix store is a read-only erofs partition checked block by
  block by dm-verity, against a root hash carried in the signed kernel image (UKI). A block that
  doesn't match reads as an I/O error. `/` is a tmpfs, so nothing written outside `/var` survives
  a reboot.
- **Nothing to log in with.** The image has no SSH daemon, no `sudo`, no package manager, and Nix
  is disabled. The console shows the maintenance ticket over a login prompt that has no password
  to accept. You run a node through its API.
- **Config from outside.** `machined` renders each service's settings from the node's signed
  config into `/run/anastro`, and every 10 seconds puts back rendered files changed outside it.

## Secure Boot and the encrypted /var

`/var` (configs, keys, sealed secrets, Postgres) is LUKS2 with a single key slot, sealed by the
node's TPM. There is no passphrase and no recovery key, so **a node needs a TPM**.

| Sealed to | What it means |
| --- | --- |
| PCR 7 | The Secure Boot state: on, and the enrolled PK, KEK, db and dbx. |
| PCR 11, by a signed policy | The UKI as measured at boot, signed by the image's PCR key. Any UKI that key signed opens `/var`; nothing else does. |
| An epoch | A release raises `anastro.image.epoch` when older ones mustn't come back (a security fix). Once a node blesses a release of a later epoch, `/var` is resealed and no earlier release opens it: downgrades are refused. |
| A generation | Every public release increments `anastro.image.generation`. Nodes reject a signed release unless its `(epoch, generation)` is newer than the immutable running image and the highest healthy, blessed release recorded on the node. Version strings do not order releases. |

So `/var` opens only on the machine that sealed it, with Secure Boot on, booting a UKI signed
with the image's keys. A new TPM, or a firmware or dbx update that changes PCR 7, leaves it
locked: reinstall the node and let it rejoin; its data comes back from its peers and backups.

`node.boot.secure_boot` defaults to true. A production node also verifies the signed PCR 11 epoch
policy and `/var` token before it becomes healthy, so an unsigned or incompletely bound upgrade
rolls back. PCR7-only nodes must be reinstalled; the production image refuses in-place migration.

:::caution
Nix builds unsigned images from public certificates and a PCR public key. The local
`anastro-secureboot-sign` command reads the db and PCR private keys at runtime and writes the signed
copy outside the Nix store. Never pass the private directory to Nix. The VM tests sign with
checked-in keys that are public test fixtures (`nix/dev/secureboot`).
:::

## Signed configs and releases

Nodes take configs and OS releases only when signed by an **operator key** (Ed25519) listed in
`cluster.operator_keys` of the config the node runs now.

- A config is signed for one node, with the time it was issued, and pinned to that node's
  endpoint ID: every other node refuses it, and a node refuses one older than the config it runs.
- Rotating operator keys is an ordinary `anastroctl cluster apply`, signed by an old key.
- `anastroctl cluster release sign <dir>` requires the configured Secure Boot db certificate and PCR
  public key. It verifies the UKI's PE architecture, Authenticode signature, `.pcrsig`, and every
  manifest hash before signing `SHA256SUMS`. Format 3 security metadata must contain a canonical,
  bounded generation. A node repeats those checks and the freshness-floor comparison against trust
  material built into its production image before publishing any staging file. Secure private-key
  storage and release signing are supported only on Linux and macOS. Other platforms fail closed
  before loading or creating a private key, or creating a signature temporary, because they do not
  have a supported atomic publication protocol.
- Operator keys are also admins of the node API (`anastroctl --as-operator`), without the
  database. On the cluster API they may only list and drain nodes and hosts.

:::caution[Maintenance mode]
A node without a config takes the first validly self-signed config that reaches it. Anyone who
can reach a fresh node can claim it, so keep new machines on a network you control until they're
configured.
:::

:::note[Not yet]
Releases aren't published to an OCI registry or signed with cosign; you build and sign them
yourself.
:::

## Network access

- **No public listeners.** `apid` listens on loopback only. Postgres (5432), Patroni (8008),
  etcd (2379, 2380) and the relay (3340) accept connections only from `network.private.cidr`. See
  [Ports](/reference/ports/).
- **iroh with pinned endpoint IDs.** Clients trust a node by the endpoint ID in their client file,
  never by its address or relay. Connections are QUIC, end-to-end encrypted between the two
  endpoints.
- **Enrolled endpoints only.** Each node keeps the list of endpoints allowed in: control-plane
  nodes, approved devices, registered host agents, and the config's operator keys. Every other
  peer is dropped right after the handshake, before a request is read, and the node's relay
  serves only enrolled endpoints. Postgres holds the list; every `apid` re-reads it every 2
  seconds, so a revoked device is disconnected everywhere within seconds.
- **No third-party relays.** Nodes run their own relays; public iroh relays and discovery are
  never used.

## Secrets

| Where | What |
| --- | --- |
| `secrets.age` | The operator bundle in the config repo: every secret nodes need before Postgres exists, encrypted with age to `[secrets] recipients`. Safe to commit. |
| On each node | Only the secrets its own config needs, sent by `anastroctl cluster unseal` (or by a peer, below), sealed with `systemd-creds` (bound to the TPM) under `/var` and unsealed at boot into a root-only tmpfs. |
| Services | Each gets its own secrets as systemd credentials, in a directory only it can read. |
| Cluster secret store | Rows in Postgres, each value under its own data key, each data key wrapped by the cluster KEK (XChaCha20-Poly1305). Postgres and its backups hold only ciphertext. |

- A node missing a secret its config needs stays **sealed**: it serves the node API and starts
  nothing else.
- A sealed control-plane node can get its secrets from a peer: the peer sends them only for a
  config one of its own operator keys signed, for a node in the same cluster, pinned to the
  endpoint asking. A node with a new disk rejoins with `anastroctl cluster apply` alone.
- `secretd` holds the KEK in locked memory, with no core dumps and no network but the database.
  No data key leaves it. Revealing a value needs `cluster:admin` and a recent strong sign-in, and
  every read and reveal is an audit event.
- Worker-only nodes hold none of the cluster's secrets; their host agents get short-lived grants
  from the control plane.

:::note[Not yet]
The KEK is delivered through the bundle's sealed-secret workflow, rather than a separate
KEK-specific unseal mechanism. Age recipients are X25519 keys only, without YubiKey or SSH
support. Patroni's passwords and WAL-G's credentials are still rendered as
files or environment, and `apid` and `schedd` share a user.
:::

Non-bootstrap secrets in the cluster store can name service consumers. Nodes deliver them as
systemd credentials and serialize consumer restarts across the cluster. A failed or long-running
restart keeps its reservation for retry. Bootstrap keys remain in the bundle workflow. See
[service delivery](/operate/secrets/#deliver-store-secrets-to-services).

HA etcd peers use mutual TLS with pinned per-member identities. Keep peer certificate renewal
and staged CA rotation in the bundle workflow described in [Networking](/operate/networking/#etcd-peer-certificates).

## Machines

Each Linux machine is a Cloud Hypervisor microVM, run as an unprivileged, sandboxed user in its own
systemd unit under `workloads.slice`, with the guest image's root filesystem attached read-only.

A machine reaches the internet and nothing else. The host agent's nftables rules drop its traffic:

- to other machines, and to the host (except replies to what the host started);
- to private, shared (CGNAT), link-local and special-purpose ranges, multicast and the reserved
  block, the cluster's private network included;
- to any network the host routes to other than its default route: the LAN it's plugged into, a
  VPN, a static route;
- from any MAC or address but the machine's own, and all IPv6.

A machine's web connections (TCP 80 and 443) go through its host's egress proxy, which logs each
connection's hostname; QUIC's handshake is read for its hostname, and dropped for the registries.
For npm, PyPI, crates.io, Go, RubyGems and Maven Central, the proxy decrypts with a certificate
authority only that machine trusts, constrained to the registries' hostnames, and
leaves out versions OSV lists as malware and versions newer than a cooldown. See
[Package firewall](/operate/package-firewall/).

Inbound traffic reaches a machine only through `apid` and the host agent. A machine's only paths
to the control plane are two vsock ports its host agent serves: one for git credentials and one
for the inference gateway's model endpoints.

Dedicated Apple Silicon workers use Tart with isolated Softnet networking. Their provisioned
macOS guests run commands as a non-admin user; privileged sockets and workspace services live
under root-controlled paths. Linux device passthrough requires a dedicated worker and whole
IOMMU groups bound to VFIO. Neither Mac nor device-backed machines can live-move or save VM
memory. Physical enforcement still needs the checks listed in [Known limitations](/reference/limitations/).

Workstation mounts use the enrolled person's current project access and filesystem grants.
Writable takeover stops the machine, waits for a durable handover and admits only one writer.
Recovery guards preserve local journals after interruption. Snapshot pins and org key shredding
require human credentials; a thread or service account cannot use them to change retention or
destroy workspace keys.

## Credentials that stay on the control plane

| Need | What the machine gets |
| --- | --- |
| Git | A GitHub installation token for one repository, read or write as the acting user's project role allows, for at most an hour. The host agent keeps it in memory and hands it to git's credential helper; it's never written to the workspace, so it can't come back through a snapshot, rollback or fork. Each mint is an audit event. |
| Model access | Nothing, unless the cluster (`inference.policy.allow_machine_tokens`) and the project both opt in. Then a machine token, injected into each command's environment, valid only from inside that machine and only for the gateway's model endpoints. Provider credentials never leave the control plane. |
| Project secrets | Values from 1Password, added to commands and terminals or written to excluded files. Binding and access changes invalidate cached values. Command output is scrubbed, including base64 and URL-encoded forms, before the agent or UI sees it. |

Tokens are revoked when the machine spins down, is destroyed, restored, attached, detached, or
changes owner, and when the acting user loses edit access.

## Authorization

Every request on both transports goes through one gate: authenticate the caller, find the
resource and its org and project, then let Cedar decide.

| Scope | Roles |
| --- | --- |
| Cluster | `cluster:admin`, `cluster:operator`, `cluster:viewer` |
| Org | `owner`, `admin`, `member`, `viewer` |
| Project | `owner`, `editor`, `viewer` |

- Cluster admins set cluster roles and disable users (`anastroctl users`). A disabled user's
  devices and API keys stop authenticating at once, their open connections close and their threads
  pause; the cluster always keeps one enabled `cluster:admin`.
- Each operation's `x-roles` in the OpenAPI document states the minimum role; those compile into
  the Cedar policies in `api/policies/`. An operation without `x-roles` fails the build, so access
  is denied by default.
- Org owners and admins act as owners of every project in their org.
- Hand-written rules add what roles can't say: sensitive actions need a device key, a service
  account can't give itself keys, and API keys can't make credentials.
- A thread acts as the user who started it, never with more than that user's project role, and
  can't approve its own actions, manage devices or call admin operations. Another editor can take
  it over, revoking its tokens.

If the acting user loses project access, the thread pauses durably and its credentials are
fenced. Another authorized person must resume or take over the work. Tool calls through Anastro's
MCP server and connector calls also check current project access, so neither can use a role the
user no longer has.

The CLI and native apps use random `.localhost` hostnames and ephemeral ports for local UI
proxies, with authentication bound to the exact origin. Signing out or changing accounts
invalidates live browser state across tabs. `apid` takes no cookies, so a browser has no way in
but a device's proxy. MCP clients reach Anastro only through `anastroctl mcp serve` on a device.

## Audit

Every authenticated request that changes something, and every refusal of an authenticated caller,
is recorded with the principal, credential type, operation, resource, decision and a request ID.
Changes to orgs, members, projects, service accounts and tokens, and every secret write, read and
reveal, are events of their own.

```sh
anastroctl org audit           # the current org's, newest first
anastroctl cluster audit       # the whole cluster's, for cluster admins
```

:::note[Not yet]
An audit view in the web UI, and exporting audit events over OTLP.
:::

## Converged nodes

A node can be both control plane and worker (`roles = ["controlplane", "worker"]`). A VM escape
there reaches the database and the secrets on that node. Use converged nodes for trusted
workloads and testing, and run untrusted workloads on dedicated workers. While a cluster has
dedicated workers, converged nodes carry the taint `controlplane:trusted-only`, and a machine
lands on one only if it tolerates that taint.
