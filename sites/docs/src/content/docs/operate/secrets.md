---
title: Secrets
description: Manage cluster credentials in secrets.age, unseal nodes, rotate keys, and enable 1Password for project secrets.
sidebar:
  order: 5
---

Cluster-level credentials—storage keys, backup encryption keys, Postgres passwords, and signing
keys—live in **`secrets.age`**, an encrypted file in your config repo. `anastroctl` decrypts it on
your workstation and pushes each node only the secrets its config needs.

Project secrets for machines (API keys, `.env` files) don't go here—those come from
[1Password](#1password).

## The `secrets.age` bundle

`secrets.age` maps secret paths (`lowercase/with_underscores-and-dashes`) to values, encrypted with
[age](https://age-encryption.org) to the keys listed in `[secrets] recipients`. Because it's
ASCII-armored ciphertext, it's safe to commit to git.

```toml
[secrets]
recipients = ["age1pq1…", "age1pq1…"]   # everyone authorized to decrypt the bundle
```

Recipients are post-quantum: `age1pq1…`, age's hybrid of ML-KEM-768 and X25519, which is what
`cluster key age` creates. Older classical recipients (`age1…`) still work, but every write warns
about them: a bundle committed to git can be recorded today and decrypted once quantum computers
can. age can't encrypt one file to both kinds, so list only one kind.

```sh
anastroctl cluster key age                                # print your recipient (creates age.key)
anastroctl cluster bundle init                            # generate built-in cluster secrets
anastroctl cluster bundle set backup/encryption_key       # hidden prompt or stdin
openssl rand -hex 32 | anastroctl cluster bundle set backup/encryption_key
anastroctl cluster bundle list                            # paths only, never values
anastroctl cluster bundle delete old/thing
anastroctl cluster bundle rewrap                          # re-encrypt to the current recipients
```

Config files reference secrets as `"secret:<path>"`.

`cluster bundle init` generates every internal key that isn't already present: Postgres passwords
(`postgres/*`), workspace keys (`dwfs/root_key`, `dwfs/lease_signing_key`), inference and
integration keys, the admin recovery key (`auth/recovery_key`), and the secret store's KEK
(`secrets/kek`). Any `init`, `set`, `delete` or `rewrap` re-encrypts the bundle to the current
`recipients` list, so newly added recipients take effect on the next edit.

### Moving to post-quantum recipients

1. Each operator runs `anastroctl cluster key age`. On an identity with only a classical key, it
   adds a post-quantum key to the same file and prints its `age1pq1…` recipient. The classical key
   stays, so the current bundle still opens.
2. Replace every classical recipient in `[secrets] recipients` with its post-quantum one, run
   `anastroctl cluster bundle rewrap`, and commit.
3. The old ciphertext is still in git history. Rotate what it held: `cluster bundle rekey` for
   each key it lists, `cluster bundle rotate-garage`, and `cluster bundle etcd-ca`.

:::danger[Back up `secrets.age` and your age keys]
You need `secrets.age` and at least one matching age private key to restore from backups. It also
holds the only copy of `dwfs/root_key`—lose it and every workspace becomes unreadable. Add more
than one recipient and store the private keys off-cluster.
:::

## Send secrets to nodes

```sh
anastroctl cluster unseal          # all nodes in your active context
anastroctl cluster unseal -n cp2
```

`unseal` pushes each node the secrets referenced by its config (plus HA Postgres passwords and
enabled feature keys; worker-only nodes only receive OTLP header secrets). Each node seals its
secrets to its TPM with `systemd-creds` under `/var`, injects them into services as systemd
credentials, and automatically restarts any service whose secret changed—no `cluster apply` needed.

- **Rotating a secret:** update it with `cluster bundle set`, then run `cluster unseal`.
- **Adding a secret for a new config change:** run `cluster unseal` *before* `cluster apply`,
  because nodes reject a config referencing a secret they don't hold yet.

## Sealed nodes

If a node's config requires a secret it doesn't have, it stays **sealed**: its node API answers
(reporting `secrets` failing in `anastroctl node status`), while all other services wait.

In a 3- or 5-node cluster, a sealed control-plane node asks its peers every 5 seconds. A peer hands
over the secrets if the requesting node's config is signed by a trusted operator key, belongs to the
same `control_plane`, and is pinned to that peer's endpoint ID. That means a replaced node unseals
itself automatically after `anastroctl cluster apply`.

Configs signed offline with `anastroctl cluster config sign` (for `ANASTROCFG` disks) aren't pinned
to an endpoint ID, so peers won't auto-unseal them—run `anastroctl cluster unseal` manually. Single
nodes have no peers and always unseal via `unseal` or `bootstrap`.

## Rotate the keys that wrap data keys

```sh
anastroctl cluster bundle rekey --kek            # secrets/kek: the cluster secret store
anastroctl cluster bundle rekey --dwfs-root      # dwfs/root_key: every org's workspace key
anastroctl cluster bundle rekey --integrations   # integrations/kek: GitHub, MCP servers, Linear, …
anastroctl cluster bundle rekey --onepassword    # onepassword/kek: 1Password service account tokens
anastroctl cluster bundle rekey --inference      # inference/kek: inference account credentials
```

Each writes a fresh key to `secrets.age` with the old one beside it (`<key>_previous`), pushes both to
every control-plane node that holds the key, waits for each node to re-wrap everything under the new
key, and drops the old one. Values only get a new wrapped data key, so nothing that compares them
sees a change. If interrupted, simply re-run it to finish, then commit the updated `secrets.age`.

## The cluster secret store

Control-plane nodes also run an encrypted secret store in Postgres (`secretd`), wrapped by
`secrets/kek`. Cluster admins manage it with:

```sh
anastroctl cluster secret list
anastroctl cluster secret set <path>            # stdin or hidden prompt
anastroctl cluster secret get <path> --reveal   # requires recent device sign-in; audited
anastroctl cluster secret rotate <path>         # generates 32 random bytes nobody sees
anastroctl cluster secret delete <path>
```

Every write, read, and reveal is audited.

## Deliver store secrets to services

You can attach service consumers to a non-bootstrap secret in the cluster store so new versions
deliver directly as systemd credentials:

```sh
anastroctl cluster secret set storage/workspaces/secret_access_key --consumer apid
anastroctl cluster secret get storage/workspaces/secret_access_key
anastroctl cluster secret rotate storage/workspaces/secret_access_key --value
```

- `--consumer` (repeatable) sets the list of services receiving that secret; removing a consumer or
  deleting the secret removes its delivered credential.
- `rotate --value` prompts or reads a replacement from stdin; omitting `--value` generates 32 random
  bytes. Use `get <path> --reveal --version <n>` to inspect a retained previous version.
- Nodes roll out updated credentials and restart consumers one node at a time. If a restart fails or
  stalls, that node holds the rollout lock until it succeeds on retry so two nodes never restart at
  once. (If that node is permanently lost, verify its restart job has stopped before clearing the
  lock—see the
  [storage secrets validation notes](https://github.com/leftshiftlabs/anastro/blob/main/docs/storage-secrets-validation.md).)

Bootstrap keys—Postgres passwords, DWFS keys, inference/integration keys, the recovery key, and
`secrets/kek`—always stay in `secrets.age`, and store delivery excludes `secretd`, `keyd`,
Postgres, and `etcd`. Keep `secrets.age` up to date for reinstalls and disaster recovery.

:::note[Not yet]
YubiKey or SSH age recipients (only X25519 keys are supported today). `[secrets] unseal` is
accepted in config but ignored—TPM and peer unsealing are always enabled.
:::

## 1Password

To let orgs connect 1Password for [project secrets](/using/secrets/), enable the integration in
`anastro.toml`:

```toml
[integrations.onepassword]
enabled = true
connect_url = ""   # optional: point at an org's 1Password Connect server instead of the SDK
```

If your bundle predates `onepassword/kek` or `integrations/kek`, run `anastroctl cluster bundle
init`, then `cluster unseal` and `cluster apply`. Nothing extra needs to be installed—the node image
bundles the 1Password SDK (`op-sdk`) alongside `opd`, which seals org service-account tokens.
Control-plane nodes need outbound HTTPS to `*.1password.com` (or your `connect_url`).

When disabled, 1Password settings stay hidden in the UI and `org 1password` commands report it's
off.

## Next

[Object storage](/operate/storage/): configure the buckets for backups and workspaces.
