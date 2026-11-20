---
title: Secrets
description: Keep the cluster's credentials in secrets.age, get them to nodes, and bring sealed nodes back.
sidebar:
  order: 5
---

The cluster's own credentials (storage keys, the backup key, Postgres passwords, signing keys) live
in **`secrets.age`**, an encrypted file in the config repo. `anastroctl` decrypts it on your
workstation and sends each node exactly the secrets its config needs. This page covers the bundle,
getting secrets to nodes, sealed nodes, and the cluster secret store.

Project secrets for machines don't go here: they come from [1Password](#1password).

## The bundle

`secrets.age` maps secret paths to values, encrypted with [age](https://age-encryption.org) to the
keys in `[secrets] recipients`. It's ASCII-armored, so it's safe to commit and diffs as a file.

```toml
[secrets]
recipients = ["age1…", "age1…"]        # one per person who may decrypt it
```

```sh
anastroctl cluster key age            # your recipient (makes ~/.config/anastro/age.key)
anastroctl cluster bundle init                # generate the cluster's own secrets the bundle lacks
anastroctl cluster bundle set backup/encryption_key   # prompts without echo, or reads stdin
openssl rand -hex 32 | anastroctl cluster bundle set backup/encryption_key
anastroctl cluster bundle list                  # paths only, never values
anastroctl cluster bundle delete old/thing
```

Config files refer to a secret by path: `"secret:storage/backups/access_key_id"`. Paths are
lowercase letters, digits, `_` and `-`, separated by `/`.

`cluster bundle init` generates, once each: the Postgres passwords (`postgres/*`), the workspace keys
(`dwfs/root_key`, `dwfs/lease_signing_key`), the inference keys, the integration keys, the admin
recovery key (`auth/recovery_key`) and the secret store's key (`secrets/kek`).

The bundle is re-encrypted to the current recipients whenever `cluster bundle set`, `delete` or `init` changes
it. Adding a recipient therefore takes effect on the next change.

:::danger[Keep the bundle]
`secrets.age` and an identity that opens it are needed to rebuild the cluster from backups. It holds
the only copy of `dwfs/root_key`: lose it and every workspace is unreadable. Keep more than one
recipient, and the identities somewhere other than the cluster.
:::

## Send secrets to nodes

```sh
anastroctl cluster unseal                     # every node in the context
anastroctl cluster unseal -n cp2
```

`unseal` sends each node the secrets its config (from the repo) references, plus the Postgres
passwords in HA mode and the keys its features use. Worker-only nodes get only the secrets for
their OTLP headers. Nodes report which secrets they lack, never values.

On the node, each secret is sealed with `systemd-creds` to its TPM and stored on `/var`, and opened
on every boot. A service that uses a secret gets it as a systemd credential, and restarts when
`unseal` brings a new value; no `apply` is needed.

**To change a secret**, set it in the bundle, then send it:

```sh
anastroctl cluster bundle set storage/backups/secret_access_key
anastroctl cluster unseal
```

**To add a secret a new config needs**, `unseal` before `apply`: `apply` refuses a config that
references a secret the node doesn't have.

## Sealed nodes

A node whose config needs a secret it doesn't hold is **sealed**: it serves its node API but starts
none of its services, and `anastroctl node status` reports `secrets` failing. It starts them once it has
everything.

A sealed control-plane node also asks its peers. Every 5 seconds it shows each peer its signed
config, and a peer sends the secrets it holds if one of its own operator keys signed that config,
it's for another node in the same `control_plane`, and it's pinned to the endpoint asking. So a
replaced node in a 3-node cluster unseals itself once you `apply` it a config.

A config is pinned when `apply` or `bootstrap` signs it with the endpoints in your client file.
One signed with `anastroctl cluster config sign` (for an `ANASTROCFG` disk) isn't, and its node waits for
`anastroctl cluster unseal`. A single node has no peers: after a reinstall, run `unseal` or `bootstrap`.

## Rotate the secret store's key

```sh
anastroctl cluster bundle rekey --kek
```

This writes a new `secrets/kek` into the bundle, sends it to every control-plane node, waits until
each has re-encrypted every stored secret with it, then drops the old key. Run it again after a
failure and it carries on. Commit the updated `secrets.age`.

## The cluster secret store

Besides the bundle, control-plane nodes run a secret store in Postgres, encrypted with
`secrets/kek` and served by `secretd`. It needs a signed-in cluster admin.

```sh
anastroctl cluster secret list
anastroctl cluster secret set <path>              # stdin or a prompt
anastroctl cluster secret get <path> --reveal     # needs a recent sign-in; audited
anastroctl cluster secret rotate <path>           # 32 random bytes nobody sees
anastroctl cluster secret delete <path>
```

Every write, read and reveal is an audit event.

## Deliver store secrets to services

Set a service consumer on a cluster-store secret to deliver new versions as systemd credentials:

```sh
anastroctl cluster secret set storage/workspaces/secret_access_key --consumer apid
anastroctl cluster secret get storage/workspaces/secret_access_key
anastroctl cluster secret rotate storage/workspaces/secret_access_key --value
```

`set` replaces the consumer list with the names you pass; repeat `--consumer` for more services.
`rotate --value` reads the replacement value from stdin or a hidden prompt. A rotation without
`--value` generates 32 random bytes. `get` shows versions and consumers without revealing values.
Use `get <path> --reveal --version <number>` to inspect the retained previous version when needed.

The node preserves configured credentials a consumer still needs, replaces matching secret
sources with the new value, and restarts consumers one node at a time. Deleting a secret or
removing a consumer removes its delivered credential. A failed or long restart keeps its
reservation until that node completes a successful retry, so another node cannot overlap it.
If the owning node disappears permanently, an operator must verify its restart jobs have ended
before manually releasing that reservation. The
[storage validation notes](https://github.com/leftshiftlabs/anastro/blob/main/docs/storage-secrets-validation.md)
describe that recovery operation.

Bootstrap keys stay in the bundle workflow, including database credentials, DWFS keys, inference
and integration keys, the recovery key and the secret-store KEK. Store delivery also excludes
`secretd`, `keyd`, Postgres and etcd themselves. Keep `secrets.age` current for reinstall and
disaster recovery; store delivery does not replace the bundle.

:::note[Not yet]
The bundle takes only age X25519 recipients, without YubiKey or SSH keys, and
`[secrets] unseal` is accepted but not read: TPM and peer unsealing are always on.
:::

## 1Password

Project secrets come from 1Password, which orgs connect themselves ([Secrets](/using/secrets/)).
The cluster only has to turn it on:

```toml
[integrations.onepassword]
enabled = true
connect_url = ""      # optional: an org's 1Password Connect server instead of 1Password's SDK
```

It needs `onepassword/kek`, which `cluster bundle init` generates, and `integrations/kek`. Run
`bundle init` if the bundle predates them, then `cluster unseal` and `cluster apply`. Nothing else
is installed: the image carries 1Password's SDK. Control-plane nodes then run `opd`, which holds the
key that seals the orgs' service account tokens, and `op-sdk`, which reaches 1Password with them.
Both need outbound HTTPS to 1Password (`*.1password.com`, or `connect_url`).

Without `[integrations.onepassword]`, the UI shows no Secrets settings and `org 1password` commands
say it's off.

## Next

[Object storage](/operate/storage/): the buckets these credentials open.
