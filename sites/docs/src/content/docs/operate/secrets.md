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

Project secrets for machines don't go here: they come from 1Password.

## The bundle

`secrets.age` maps secret paths to values, encrypted with [age](https://age-encryption.org) to the
keys in `[secrets] recipients`. It's ASCII-armored, so it's safe to commit and diffs as a file.

```toml
[secrets]
recipients = ["age1…", "age1…"]        # one per person who may decrypt it
```

```sh
anastroctl secret identity            # your recipient (makes ~/.config/anastro/age.key)
anastroctl secret init                # generate the cluster's own secrets the bundle lacks
anastroctl secret set backup/encryption_key   # prompts without echo, or reads stdin
openssl rand -hex 32 | anastroctl secret set backup/encryption_key
anastroctl secret ls                  # paths only, never values
anastroctl secret rm old/thing
```

Config files refer to a secret by path: `"secret:storage/backups/access_key_id"`. Paths are
lowercase letters, digits, `_` and `-`, separated by `/`.

`secret init` generates, once each: the Postgres passwords (`postgres/*`), the workspace keys
(`dwfs/root_key`, `dwfs/lease_signing_key`), the inference keys, the integration keys, the admin
recovery key (`auth/recovery_key`) and the secret store's key (`secrets/kek`).

The bundle is re-encrypted to the current recipients whenever `secret set`, `rm` or `init` changes
it. Adding a recipient therefore takes effect on the next change.

:::danger[Keep the bundle]
`secrets.age` and an identity that opens it are needed to rebuild the cluster from backups. It holds
the only copy of `dwfs/root_key`: lose it and every workspace is unreadable. Keep more than one
recipient, and the identities somewhere other than the cluster.
:::

## Send secrets to nodes

```sh
anastroctl unseal                     # every node in the context
anastroctl unseal -n cp2
```

`unseal` sends each node the secrets its config (from the repo) references, plus the Postgres
passwords in HA mode and the keys its features use. Worker-only nodes get only the secrets for
their OTLP headers. Nodes report which secrets they lack, never values.

On the node, each secret is sealed with `systemd-creds` to its TPM and stored on `/var`, and opened
on every boot. A service that uses a secret gets it as a systemd credential, and restarts when
`unseal` brings a new value; no `apply` is needed.

**To change a secret**, set it in the bundle, then send it:

```sh
anastroctl secret set storage/backups/secret_access_key
anastroctl unseal
```

**To add a secret a new config needs**, `unseal` before `apply`: `apply` refuses a config that
references a secret the node doesn't have.

## Sealed nodes

A node whose config needs a secret it doesn't hold is **sealed**: it serves its node API but starts
none of its services, and `anastroctl status` reports `secrets` failing. It starts them once it has
everything.

A sealed control-plane node also asks its peers. Every 5 seconds it shows each peer its signed
config, and a peer sends the secrets it holds if one of its own operator keys signed that config,
it's for another node in the same `control_plane`, and it's pinned to the endpoint asking. So a
replaced node in a 3-node cluster unseals itself once you `apply` it a config.

A config is pinned when `apply` or `bootstrap` signs it with the endpoints in your client file.
One signed with `anastroctl config sign` (for an `ANASTROCFG` disk) isn't, and its node waits for
`anastroctl unseal`. A single node has no peers: after a reinstall, run `unseal` or `bootstrap`.

## Rotate the secret store's key

```sh
anastroctl secret rekey --kek
```

This writes a new `secrets/kek` into the bundle, sends it to every control-plane node, waits until
each has re-encrypted every stored secret with it, then drops the old key. Run it again after a
failure and it carries on. Commit the updated `secrets.age`.

## The cluster secret store

Besides the bundle, control-plane nodes run a secret store in Postgres, encrypted with
`secrets/kek` and served by `secretd`. It needs a signed-in cluster admin.

```sh
anastroctl secret store ls
anastroctl secret store set <path>              # stdin or a prompt
anastroctl secret store get <path> --reveal     # needs a recent sign-in; audited
anastroctl secret store rotate <path>           # 32 random bytes nobody sees
anastroctl secret store rm <path>
```

Every write, read and reveal is an audit event.

:::note[Not yet]
Services don't read the cluster secret store yet: they get their secrets from the bundle through
`unseal`. The bundle takes only age X25519 recipients (no YubiKey or SSH keys), and
`[secrets] unseal` is accepted but not read: TPM and peer unsealing are always on.
:::

## Next

[Object storage](/operate/storage/): the buckets these credentials open.
