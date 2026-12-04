---
title: Security model
description: How Anastro secures the OS image, disk encryption, signed configs, networking, secrets, microVMs, and authorization.
sidebar:
  order: 4
---

Anastro's security model, layer by layer, as built today. For the full long-term design, start at
[The OS image](https://github.com/leftshiftlabs/anastro/blob/main/docs/spec.md#3-the-os-image) in
the spec.

## Immutable, verified node OS

Every Linux node runs the same cluster-agnostic image:

- **Read-only, dm-verity checked:** the Nix store sits on a read-only `erofs` partition verified
  block-by-block by `dm-verity` against a root hash embedded in the signed kernel image (UKI).
  Tampered blocks fail as I/O errors, and `/` is a `tmpfs` wiped on every reboot.
- **No login surface:** no SSH daemon, no `sudo`, no package manager, and no writable Nix. The
  console prints the maintenance ticket over a passwordless-disabled prompt. All management happens
  over the authenticated node API.
- **Continuous config enforcement:** `machined` renders service configs from the signed node config
  into `/run/anastro` and reconciles them every 10 seconds.

## Secure Boot and TPM-sealed `/var`

`/var` (config, keys, sealed secrets, Postgres) is LUKS2-encrypted with a single TPM-sealed slot—no
passphrase and no recovery key, so every node requires a TPM 2.0.

| Binding | What it enforces |
|---|---|
| PCR 7 | Secure Boot is active with the enrolled PK, KEK, db, and dbx (the project's release keys or your own) |
| PCR 11 (signed policy) | The booted UKI was signed by the image's PCR key |
| `epoch` | Raising `anastro.image.epoch` reseals `/var` on boot so older-epoch images can never unlock it again |
| `generation` | Every public release increments `anastro.image.generation`; nodes reject anything not strictly newer than both the running image and the highest blessed release on disk |

If the TPM changes, or a firmware/dbx update alters PCR 7, `/var` stays locked—reinstall the node
and let it rejoin from peers or backups. Production nodes require `node.boot.secure_boot = true`
and fail health checks (rolling back) if Secure Boot or PCR 7 + PCR 11 sealing is missing.

:::caution
Nix builds unsigned images using only public certificates and the PCR public key. Local signing
(`anastro-secureboot-sign`) reads private keys at runtime and writes outside `/nix/store`—never
pass private keys into Nix. Automated VM tests use checked-in public test fixtures under
`nix/dev/secureboot`.
:::

## Signed configs and releases

Nodes only accept configs and OS releases signed by an Ed25519 **operator key** listed in their
*current* `cluster.operator_keys`:

- Every config is signed for one specific node, pinned to its iroh endpoint ID, and timestamped so
  older configs cannot be replayed.
- An operator or deploy key listed in `cluster.ml_dsa_keys` signs **hybrid**: an ML-DSA-65
  signature (FIPS 204, from a key derived from the same seed) beside the Ed25519 one, and nodes
  and clients refuse its configs, releases and well-known documents without both.
  `cluster.signatures` is `hybrid` by default: once any key is pinned, every operator and deploy
  key must be. New clusters start pinned; an existing cluster, once every node is upgraded,
  applies a config pinning all its keys (`anastroctl cluster key operator --ml-dsa`,
  `cluster key deploy --ml-dsa`). `signatures = "ed25519"` allows unpinned keys.
- `anastroctl cluster release sign <dir>` independently verifies the UKI's architecture,
  Authenticode signature, `db.crt`, `.pcrsig`, canonical format-3 generation metadata, and all
  manifest hashes before writing `SHA256SUMS.sig`. Nodes repeat every check against their baked-in
  trust anchors before writing the spare slot. Private-key storage and release signing are
  supported on Linux and macOS only (other platforms fail closed).
- Operator keys are admins of the node API (`--as-operator`) without needing Postgres, and are
  limited to listing and draining hosts on the cluster API. Since an operator key's public half
  is published, a key in `cluster.ml_dsa_keys` must also prove each iroh connection with its
  ML-DSA-65 key: `anastroctl` signs a value only that connection's TLS session has, and nodes
  refuse the key's requests without it. Under `hybrid` that applies to every operator and deploy
  key.
- Project releases are built from a `v*` tag by `.github/workflows/release.yml` and signed with the
  project's db and PCR keys, which only that workflow's `release` environment holds and which run
  only once a maintainer approves. Each asset carries a build provenance attestation
  (`gh attestation verify <file> --repo leftshiftlabs/anastro`). Each architecture's release manifest
  lists every file's GitHub URL and SHA-256 and is signed with the project's db key.
  `anastroctl cluster upgrade --release` checks that signature, then signs the manifest with your
  operator key; nodes take only a manifest your operator key signed, and only files matching it.
  So the project can't push a release onto a cluster, and `releases.anastro.dev`, which serves the
  manifests, can't change one.

:::caution[Maintenance mode]
An unconfigured node in maintenance mode trusts the first validly self-signed config it receives.
Keep fresh machines on a trusted network until installed.
:::

:::note[Not yet]
Rotating or revoking a Secure Boot db key on installed nodes: a leaked project db key would need
every node's Secure Boot keys reset by hand.
:::

## Network boundaries

- **Zero public API listeners:** `apid` binds loopback only; Postgres (5432), Patroni (8008),
  `etcd` (2379/2380), relays (3340), and Garage (3901/3903) accept connections only from
  `network.private.cidr` ([Ports](/reference/ports/)).
- **Pinned iroh endpoints:** clients authenticate nodes by cryptographic `node_id` over end-to-end
  encrypted QUIC, never trusting IP addresses or relay URLs.
- **Allowlisted peers only:** nodes drop unknown peers right after the QUIC handshake (and relays
  only forward enrolled peers). `apid` refreshes the enrolled list from Postgres every 2 seconds,
  cutting off revoked devices within seconds. Public iroh relays and discovery are never used.
- **Mutual TLS for `etcd`:** HA `etcd` peers authenticate with per-member mTLS certificates managed
  via `secrets.age` ([`etcd` peer certificates](/operate/networking/#etcd-peer-certificates)).
- **TLS for Postgres:** in HA clusters, connections between nodes to Postgres (from `apid`, `schedd`
  and replicas) use TLS 1.3 with each node's `etcd` peer certificate.
- **Required hybrid key exchange for iroh:** Before handing an incoming or outgoing QUIC connection
  to the application, Anastro checks that it negotiated X25519MLKEM768. This protects recorded
  application traffic against future breaks of classical key exchange, for direct and relayed
  connections. It does not cover the rejected handshake itself or the separate HTTPS hop to a relay.
  **Rollout from v0.0.3 or older:** first use an intermediate build that offers X25519MLKEM768
  without requiring it (main at `d5d9260e` is one such build). Upgrade `anastroctl` first, then all
  nodes, host agents, and desktop clients to that intermediate version. Do not roll out a build
  that enforces hybrid directly from v0.0.3; the old and new peers cannot manage, unseal, or live
  migrate across that version gap.
- **Hybrid key exchange preferred elsewhere:** `etcd` peers, HA Postgres and supported outbound
  HTTPS clients can negotiate X25519MLKEM768. Those paths can still fall back, and externally
  managed services must be checked hop by hop. In HA mode, the Postgres clients require encryption
  but do not yet verify the server certificate. Standalone Postgres does not use this HA TLS setup.

### What is not yet post-quantum

Hybrid key exchange protects confidentiality, not identity. Iroh node, device and host-agent
identities still use Ed25519. The ML-DSA-65 session proof above protects pinned operator and deploy
keys, not the identity of the node accepting the connection. The macOS Tart guest SSH tunnel does
not enforce hybrid key exchange and still uses classical SSH identities. Project release manifests,
UEFI Secure Boot and TPM PCR-policy signatures still use classical keys; the operator's separate
hybrid release approval does not replace those trust anchors.

For an existing cluster, pin every operator and deploy key after upgrading all nodes. If a
classically encrypted `secrets.age` was ever committed, [migrate the bundle to hybrid recipients and
rotate the affected secrets](/operate/secrets/#moving-to-post-quantum-recipients). Rewrapping alone
does not protect ciphertext already copied from Git history.

## Secrets at rest and in transit

| Layer | Protection |
|---|---|
| `secrets.age` | Age-encrypted operator bundle in git holding pre-Postgres cluster secrets |
| Node disk (`/var`) | Only the secrets that node's config needs, TPM-sealed via `systemd-creds` and unsealed into root-only `tmpfs` at boot |
| Node services | Injected as per-service systemd credentials |
| Cluster secret store | Encrypted rows in Postgres (per-value data keys wrapped by `secrets/kek` with XChaCha20-Poly1305); Postgres and backups see only ciphertext |

- Nodes missing required secrets stay **sealed** (node API only). Sealed control-plane nodes can
  unseal from peers only when presenting an operator-signed config pinned to their own endpoint ID.
- `secretd` keeps `secrets/kek` in locked memory (no core dumps, database-only network). Revealing
  a secret requires `cluster:admin` on a recently signed-in device and is audited.
- Non-bootstrap secrets in the cluster store can deliver directly to service consumers with
  serialized restarts ([Deliver store secrets to services](/operate/secrets/#deliver-store-secrets-to-services)).
- Worker-only nodes hold no cluster secrets—only short-lived, scoped grants from the control plane.

:::note[Not yet]
Separate KEK unsealing outside `secrets.age`, YubiKey/SSH age recipients, credential-only delivery
for Patroni/WAL-G secrets, and separate OS users for `apid` and `schedd`.
:::

## Machine isolation

Linux machines run as Cloud Hypervisor microVMs under unprivileged, sandboxed systemd units in
`workloads.slice` with read-only guest root images.

Host `nftables` rules restrict each Linux machine to the public internet only—blocking traffic to:
- other machines and the host itself (beyond replies to host-initiated traffic),
- private, CGNAT, link-local, multicast, and reserved IP ranges (including the cluster LAN),
- any non-default route on the host (LAN, VPNs, static routes), and
- spoofed source MACs/IPs and all IPv6.

Web traffic (TCP 80/443) passes through `anastro-egress`, which logs SNI/hostnames and inspects
npm, PyPI, crates.io, Go, RubyGems, and Maven Central using a per-machine registry-constrained CA
([Package firewall](/operate/package-firewall/)). A machine's only paths to the control plane are
two host-served `vsock` ports for git credentials and (when opted in) the inference gateway.

GPU/USB passthrough requires dedicated workers with whole IOMMU groups bound to VFIO. Device-backed
machines can't live-move or save VM memory.

Workstation mounts enforce the user's live project roles and grants; writable takeover stops the
machine, waits for a Portable checkpoint, and guarantees single-writer ownership. Snapshot pins and
org key shredding require human credentials.

## Scoped, short-lived machine credentials

| Integration | What reaches the machine |
|---|---|
| GitHub | Single-repo installation token (read or write matching the acting user's role), valid ≤1 hour, held in memory by `hostagent`—never written to `/workspace` |
| Inference | Nothing by default. When both cluster and project opt in, a machine-bound gateway token scoped to model endpoints only—provider keys never leave the control plane |
| 1Password secrets | Injected into env vars or snapshot-excluded files; invalidated on binding/role changes; values scrubbed from output (including base64 and URL-encoded forms) before reaching the agent or UI |

Machine tokens are revoked automatically on spin-down, destroy, restore, attach/detach, owner
change, or loss of edit access.

## Authorization

Every request on every transport runs through a single gate: authenticate the caller, resolve the
target resource's org and project, and evaluate Cedar policies.

| Scope | Roles |
|---|---|
| Cluster | `cluster:admin`, `cluster:operator`, `cluster:viewer` |
| Org | `owner`, `admin`, `member`, `viewer` |
| Project | `owner`, `editor`, `viewer` |

- **Deny by default:** every OpenAPI operation must declare `x-roles` (compiled into `api/policies/`);
  unannotated endpoints fail the build. Org owners and admins automatically act as project owners.
- **Hand-written guardrails:** sensitive actions require a human device key, service accounts can't
  mint keys, and API keys can't mint new credentials.
- **Acting-as enforcement:** threads and machines inherit the acting user's permissions, can never
  approve their own actions or manage users/devices, and pause immediately with fenced credentials
  if that user loses project access. MCP and connector calls re-check live project roles on every
  request.
- **Instant disable:** disabling a user (`anastroctl users disable`) immediately drops their open
  connections, invalidates devices and API keys, and pauses their threads. At least one enabled
  `cluster:admin` is always preserved.
- **Origin-bound local UI:** `anastroctl ui` and native apps serve on random `.localhost` origins
  with ephemeral ports and no server-side cookies; signing out clears live state across all tabs.

## Audit logging

Every mutating request, every refused authenticated request, and every membership, key, token, or
secret event is logged with caller, credential type, acting-as user, operation, resource, decision,
and request ID. Inspect logs in **Ops → Audit** or via `anastroctl org audit` and
`anastroctl cluster audit`.

:::note[Not yet]
Exporting audit events over OTLP.
:::

## Converged nodes

Running `controlplane` and `worker` on the same box means a VM escape reaches Postgres and cluster
secrets in memory. Keep untrusted workloads on dedicated worker-only nodes; once dedicated workers
exist, converged nodes automatically carry the `controlplane:trusted-only` taint.

## Reporting a vulnerability

Report security problems privately through
[GitHub private vulnerability reporting](https://github.com/leftshiftlabs/anastro/security/advisories/new)
rather than opening a public issue. See
[`SECURITY.md`](https://github.com/leftshiftlabs/anastro/blob/main/SECURITY.md) for scope and what
to include.
