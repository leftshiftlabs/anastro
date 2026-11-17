---
title: Recovery
description: Replace a dead node, reset one, rebuild a cluster from backups, and recover a locked-out admin.
sidebar:
  order: 12
---

This page covers bringing nodes and clusters back: replacing a node, resetting one, managing etcd
members, rebuilding from backups, and recovering an admin who lost every device. It ends with what
the cluster does on its own when things fail.

## Replace a dead node

In a 3- or 5-node cluster, a node with new hardware, or a new disk, rejoins under its old name.

1. If the old node won't come back, remove its etcd member so it stops counting towards quorum:

   ```sh
   anastroctl cluster etcd remove-member cp2 --as-operator
   ```

2. Boot the new hardware from the installer, and read its ticket from the console.
3. Update `nodes/cp2.toml` with its disk IDs and MAC address:

   ```sh
   anastroctl node inspect <ticket>
   ```

4. Give it its config:

   ```sh
   anastroctl cluster apply -n cp2 --maintenance <ticket>
   ```

5. Replace cp2's entry in your client file with the one `apply` printed (it has a new endpoint ID),
   then apply every node, so each one's config names the new endpoint:

   ```sh
   anastroctl cluster apply
   ```

The new node gets its secrets from its peers, replaces its own etcd member if it's still listed,
and copies the database from the Postgres leader. Watch it with `anastroctl node status --as-operator`.

A single node can't be replaced this way: install it again and [restore](#lose-every-node).

## Reset a node

`reset` makes a node forget its cluster and reboot into maintenance mode:

```sh
anastroctl node reset -n cp2              # say what it would erase
anastroctl node reset -n cp2 --yes        # erase it
```

It drains the node's machines first. It erases the node's config and secrets, its etcd, Patroni and
Postgres data, what `apid` keeps, and `local` stores' objects. It keeps the node's key, so the node
comes back as the same endpoint and prints its ticket. Bring it back with:

```sh
anastroctl cluster apply -n cp2 --maintenance <ticket>
anastroctl cluster host uncordon cp2 --as-operator     # if it's a host
```

In a 3- or 5-node cluster it rejoins like a replaced node. Until a config arrives over the network,
it ignores any `ANASTROCFG` disk still attached.

| Flag | Effect |
|---|---|
| `--yes` | Erase; without it, only report |
| `--full` | Also destroy `/var`'s encryption key and the node's key: it comes back as a new machine, with a new endpoint ID |
| `--force` | Reset even if the other etcd members would lose quorum, or the Postgres primary can't be handed off |
| `--allow-stop` | Stop machines that can't move rather than hold the drain |

## etcd members

```sh
anastroctl cluster etcd members --as-operator
anastroctl cluster etcd remove-member <name> --as-operator
```

`remove-member` refuses while that member's etcd still answers. A node that comes back with its etcd
data gone joins as a new member on its own.

## Lose every node

To rebuild a cluster from its backups you need the config repo, `secrets.age` with an identity for
it, your operator key, and access to the backups bucket.

1. Install every node from the installer with `apply -n <node> --maintenance <ticket>`, with
   `[backup] enabled = true` and the same `backup.store` in the config.
2. Put the new endpoints in your client file.
3. Bring the cluster up and restore into it:

   ```sh
   anastroctl cluster bootstrap --restore-from backups
   anastroctl cluster bootstrap --restore-from backups --target-time 2026-11-02T13:55:00Z -n cp1
   ```

`bootstrap` first brings up an empty cluster, checks the store holds another database's base
backups, then restores them on `-n <node>` (default: the first node in the client file), which leads
the restored cluster. It waits for every node and takes a base backup. Worker-only nodes listed in the
client file learn the new control-plane endpoints from the same `bootstrap`. You lose at most the WAL that wasn't archived
yet, about a minute.

If you lost the operator key too, put a new one in `cluster.operator_keys` before installing:
a node's first config only has to be signed by a key it lists.

## A locked-out admin

A cluster admin who lost every device can sign a new one in with the bundle's recovery key, from any
machine with `secrets.age`, an identity for it and a client file naming the nodes:

```sh
anastroctl cluster recover                    # the first admin
anastroctl cluster recover --user <admin>
```

It reaches the cluster over iroh as the recovery key itself, which the nodes and relays admit only
for this, signs the request with it, and enrolls the device it runs on for that admin. No node holds
the key's private half. Other users are recovered by an admin with
`anastroctl org member recover <user>`.

## When things fail

| Failure | What happens | Data lost |
|---|---|---|
| A replica node dies | The cluster carries on | None |
| The primary dies | Patroni fails over to a replica; clients reconnect | None |
| 2 of 3 nodes die | etcd loses quorum; Postgres stops taking writes until a node returns | None |
| An upgrade doesn't get healthy | The node falls back to the version before; the rollout stops | None |
| The TPM won't open `/var` (new TPM, firmware or Secure Boot database change) | The node can't boot its data; reinstall it and it rejoins | None in HA; restore a single node |
| The backups store is unreachable | WAL waits on disk; `WalArchiveStalled` after 5 minutes | None unless the disk fills |
| A workload starves a converged node | The `workloads.slice` caps hold | None |
| A host agent restarts | Machines keep running; the new agent adopts them | None |
| A host loses the control plane | Machines keep running as they were; one that exits is started again | None |
| The workspaces store is unreachable | Machines keep working; snapshots wait to upload | None while the host lives |
| `keyd` is down | Mounted workspaces carry on; new mounts and moves fail; `KeyProviderUnavailable` | None |
| The threads runtime crashes on a node | Another node picks up its threads | None |
| Every node is lost | [Rebuild from backups](#lose-every-node) | About a minute of writes |

## Next

[Observability](/operate/observability/).
