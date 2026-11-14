---
title: Object storage
description: Configure the buckets for backups and workspaces, test them, and move between stores.
sidebar:
  order: 6
---

Anastro keeps two kinds of data in object storage: Postgres **backups**, and machines'
**workspaces** (every snapshot of their files). Each goes to a named store under
`[storage.<name>]`. This page covers configuring stores, testing them, workspace garbage collection,
and moving to another store.

## Stores

A feature names the store it uses: `backup.store` and `filesystem.store`.
Thread payloads currently live inline in Postgres. `pidurable.payload_store` is accepted for
configuration compatibility, but no writer stores thread payload objects there.
Backups and workspaces must use different buckets, and no two stores may
overlap; validation refuses either.

| Provider | Fields | Use |
|---|---|---|
| `r2` | `account_id`, `bucket`, `prefix`, credentials, `temp_credentials` | Cloudflare R2 |
| `s3` | `endpoint`, `region`, `bucket`, `prefix`, `path_style`, credentials, `sts_role_arn` | AWS S3 and S3-compatible stores (Garage, SeaweedFS, MinIO) |
| `garage` | `replication` | Workspaces only: [Garage](https://garagehq.deuxfleurs.fr/) on the cluster's own `storage` nodes |
| `local` | `path`, under `/var/lib/anastro-objects/` | Single-node clusters only: a directory on the node's disk |

A `prefix` ends with `/`. For `s3`, `endpoint` defaults to AWS's for `region` (default
`us-east-1`), and `path_style` defaults to `true`.

### R2

```toml
[storage.backups]
provider          = "r2"
account_id        = "a1b2c3d4e5f6"
bucket            = "anastro-prod-backups"
prefix            = "pg/"
access_key_id     = "secret:storage/backups/access_key_id"
secret_access_key = "secret:storage/backups/secret_access_key"

[storage.workspaces]
provider          = "r2"
account_id        = "a1b2c3d4e5f6"
bucket            = "anastro-prod-workspaces"
access_key_id     = "secret:storage/workspaces/access_key_id"
secret_access_key = "secret:storage/workspaces/secret_access_key"
temp_credentials  = { api_token = "secret:storage/workspaces/cf_api_token", max_ttl = "1h" }
```

Make two buckets and three tokens:

| Token | Permission | Secrets |
|---|---|---|
| Backups | Object read and write on the backups bucket | `storage/backups/access_key_id`, `secret_access_key` |
| Workspaces | Object read, write and delete on the workspaces bucket | `storage/workspaces/access_key_id`, `secret_access_key` |
| Minting | A Cloudflare API token that may create R2 temporary credentials for the workspaces bucket | `storage/workspaces/cf_api_token` |

Optionally, add a bucket lock rule on the backups bucket so a compromised control plane can't
delete recent backups.

### S3

A workspaces store on S3 needs `sts_role_arn`: hosts get read-only credentials for it through STS
`AssumeRole`.

```toml
[storage.workspaces]
provider          = "s3"
endpoint          = "https://s3.example.com"
bucket            = "anastro-workspaces"
access_key_id     = "secret:storage/workspaces/access_key_id"
secret_access_key = "secret:storage/workspaces/secret_access_key"
sts_role_arn      = "arn:aws:iam::123456789012:role/anastro-workspaces-read"
```

### Garage, in the cluster

The workspaces store can live on the cluster's own disks. Nodes with the `storage` role run Garage,
and an Anastro gateway in front of it gives hosts the same scoped credentials as R2 does. There's no
bucket, endpoint or token to set up: Anastro makes them.

```toml
# anastro.toml
[storage.workspaces]
provider    = "garage"
replication = 3          # copies of each object, on different storage nodes; default 3

# nodes/cp1.toml
[node]
roles = ["controlplane", "storage"]

[node.storage]
objects_disk = "/dev/vdb"   # formatted if it has no filesystem
zone         = "rack-a"     # the failure domain, e.g. the physical host; default the node's name
capacity     = "90%"        # of objects_disk Garage may use (default 90%)
```

- **Copies.** Garage keeps `replication` copies, each on another storage node, spread over as many
  zones as there are, and writes need most of them. With three copies, any one storage node can be
  down, for an upgrade say, without stopping writes. Set `zone` to what fails together: on two
  physical hosts with several nodes each, the host's name. `replication` can be at most the number
  of storage nodes.
- **Disks.** A multi-node cluster needs `objects_disk` on each storage node. Without it, on a
  single-node cluster, Garage uses a directory on the node's own disk.
- **Secrets.** `anastroctl cluster bundle init` makes the gateway's key and Garage's key, RPC
  secret and admin token. Run it after adding the store, then `anastroctl cluster unseal`. A storage
  node that isn't a control-plane node gets its secrets from `unseal` only; control-plane peers
  don't hand them over.
- **Network.** Storage nodes reach each other on 3901 and 3903, which only `network.private.cidr`
  may reach. Every other node reaches the gateways over iroh, through `127.0.0.1:7448` on itself.
- **Backups stay outside.** Only the workspaces store can be `garage`. Keep backups on R2 or S3,
  since a cluster can't restore itself from its own disks. Nothing copies the workspaces out of the
  cluster either; if you need that, stay on R2.

Each storage node's gateway connects its Garage to the others, adds the node to Garage's layout,
and, once there are nodes enough, makes the bucket. `journalctl -u anastro-objects` on a storage
node says `garage is ready` when it has. Then test it like any store:

```sh
anastroctl cluster storage test workspaces
```

#### Rotate Garage credentials or remove a storage role

Upgrade every node to a release that understands Garage credential generations before the first
rotation. `cluster bundle init` adds generation zero without changing an existing credential, so
it is safe to run and unseal during a rolling software upgrade.

For a routine rotation:

```sh
anastroctl cluster bundle rotate-garage
git add secrets.age && git commit -m 'Rotate Garage credentials'
anastroctl cluster unseal -n <each-storage-node>
anastroctl cluster unseal
anastroctl cluster storage test workspaces
```

`unseal` sends the role's complete credential set as one generation. A node refuses a partial set, an older generation,
or different values replayed at the same generation. Each storage node restarts Garage and its
gateway with the new systemd credentials. The new Garage S3 key is imported and granted before the
old key is retired. Garage enforces a five-minute expiration even if reconciliation stops, and the
gateway accepts credentials derived from its previous key only to the matching deadline. After that,
both old paths fail. Unseal the storage nodes before the control-plane clients so new client credentials
never reach an old gateway. RPC uses one cluster-wide secret, so replicated writes can pause while
fewer than a Garage quorum have restarted; unseal all storage nodes in one maintenance window.

To remove `storage` from a node without giving that node the replacement credentials:

1. Edit its node file to remove the role and run `bundle rotate-garage`.
2. Unseal the nodes that will remain storage nodes, naming them with `-n`. Do not unseal the node
   being removed yet.
3. Apply the removed node's config within the five-minute overlap. The node first verifies that
   Garage has bounded (or already removed) its old S3 identity; otherwise the apply is refused. It then stops `anastro-objects` before
   Garage, removes their rendered files and systemd credential drop-ins, and deletes sealed and
   plaintext Garage secrets its remaining roles do not need.
4. Apply the other configs, then unseal the removed node. The second unseal is idempotent cleanup.
5. Wait for `revoking the superseded garage key` in `anastro-objects` logs and run `storage test`.

If any step fails, rerun it. Garage keeps the accepted generation in the managed key name, and each
Garage data directory keeps a generation floor. Restoring a stale rendered file, sealed secret, or
process environment cannot lower either one. Disaster recovery must restore the current
`secrets.age`; restoring an older bundle is intentionally refused after a newer generation has run.

To move existing workspaces onto it, see [Move to another store](#move-to-another-store).

### Who gets which credentials

The store's own credentials never leave the control plane. Hosts read workspaces with temporary,
read-only credentials scoped to one org's prefix and valid for about as long as their lease, and
write each new pack through a presigned URL that can store only that one object. Hosts can never
delete or overwrite anything; only garbage collection deletes. The backups store's credentials go
only to the Postgres primary's archiving.

## Test a store

```sh
anastroctl cluster storage test backups
anastroctl cluster storage test workspaces -n cp2
```

From a node, with its credentials: put, get, range-get, list and delete a probe object, and check
the store's clock is within 5 minutes of the node's. For the workspaces store it also mints hosts'
credentials and a presigned upload, and proves neither can delete, overwrite, or read outside its
org's prefix. Run it after setting the secrets and `anastroctl cluster unseal`.

## Workspace garbage collection

A checkpoint is **Portable** once its files are uploaded to object storage. A local checkpoint
can record work before those uploads finish. Moves, worker removal and writable workstation
takeover wait for the required durable checkpoint; lease expiry does not make an unuploaded
workspace safe to discard. Peer transfers stage and flush data before the writer releases it.

The `schedd` leader collects unreferenced workspace data on `[filesystem.gc] schedule`:

```toml
[filesystem.gc]
schedule         = "daily 04:30"   # UTC
grace            = "24h"           # protects uploads not yet committed
delete_after     = "7d"            # how long unreferenced data waits before it's deleted
orphan_retention = "30d"           # snapshots orphaned by a restore stay adoptable this long
```

Data a deleted workspace held alone is gone within about `grace` + `delete_after` + a day. With
backups on, `backup.policy.pitr_window` must be no longer than `delete_after`, so a restore never
points at deleted data.

User pins, retained thread links and fork heads protect their snapshots. Pinning is serialized
with garbage collection, so a successful pin cannot race deletion. Archived-thread machine
expiry also checks retention, attachments, pins and interrupted writer recovery. See
[machine retention](/using/machines/#keep-a-machine-after-archive).

```sh
anastroctl cluster fs status        # the last pass, and whether GC waits for a reindex
anastroctl cluster fs gc            # the last pass in full
anastroctl cluster fs gc --now      # run a pass now and wait for it
```

The sidecar also collects abandoned rollback branches after `[pidurable] rolled_back_retention`,
30 days by default. Surviving forks retain the history they inherit. This cleans up unreachable
inline thread records in Postgres; there is no separate thread-payload object prefix to collect.

## Rotate workspace encryption keys

Rotate the DWFS root without rewriting workspace contents:

```sh
anastroctl cluster bundle rekey --dwfs-root
```

The CLI updates `secrets.age`, sends the new and previous roots to control-plane nodes, rewraps
org keys, and drops the previous root after completion. Rerun after a failure to continue, and
commit the updated bundle. This is separate from `cluster bundle rekey --kek`, which rotates the
cluster secret store's key.

An org's human owner can permanently destroy its workspace keys using
`anastroctl cluster fs org shred <org UUID> --confirm 'shred <org UUID>'`. Thread credentials,
service accounts and API tokens cannot do this. It makes the org's encrypted workspace data
unreadable, but old key copies remain recoverable from backups until those backups expire.

For local access to workspace files, see [Workspace mounts](/using/workspace-mounts/).

## Move to another store

To move a cluster's workspaces between stores, such as from a `local` store to R2, or from R2 to
Garage in the cluster:

```sh
anastroctl cluster storage migrate workspaces --to workspaces-r2
anastroctl cluster apply
anastroctl cluster storage migrate workspaces --to workspaces-r2
```

Define `[storage.workspaces-r2]` first, and `unseal` its secrets. `migrate` copies every object on a
node (for a `local` store, the node that holds it), checking each one's BLAKE3 hash and skipping
objects the target already has. It then edits `anastro.toml`: the features that used the old store
now name the new one, and the old store gets `read_only = true`. Apply, then run it again to copy
what was written before the nodes switched. Snapshot IDs don't change.

:::note[Not yet]
Reporting storage use per org, and an alert for an unreachable store. For a `garage` store,
`storage status` (Garage's layout and health), removing a storage node, and changing
`replication` once it holds data.
:::

## Next

[Backups](/operate/backups/).
