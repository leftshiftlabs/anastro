---
title: Backups
description: Back up the cluster's database to object storage, verify the backups, and restore to a point in time.
sidebar:
  order: 7
---

All cluster state (users, projects, threads, machines, the workspace catalog, stored secrets) is in
Postgres, and Postgres is what Anastro backs up: continuous WAL archiving plus scheduled base
backups, with WAL-G, to the backups store. Workspace files aren't copied: they already live in the
[workspaces store](/operate/storage/). This page covers turning backups on, checking them, and
restoring.

## Turn backups on

```toml
[backup]
enabled = true
store   = "backups"                 # a [storage.backups] store

[backup.policy]
base_backup    = "daily 03:15"      # UTC, or "weekly sun 03:15"
retain_full    = 7                  # base backups kept
pitr_window    = "7d"               # at most filesystem.gc.delete_after
encryption_key = "secret:backup/encryption_key"

[backup.verify]
enabled  = true
schedule = "weekly sun 05:00"       # UTC
```

```sh
openssl rand -hex 32 | anastroctl cluster bundle set backup/encryption_key
anastroctl cluster unseal
anastroctl cluster storage test backups
anastroctl cluster apply
anastroctl cluster backup now
```

Backups are encrypted on the node with `encryption_key` (32 bytes, hex); the store sees only
ciphertext. `backup.*` and `storage.*` changes apply live. Until backups are on, WAL is dropped
rather than kept, so take a base backup with `backup now` as soon as they are: point-in-time restore
covers nothing before the first one.

A cluster without backups raises the `BackupsDisabled` alert. With one node, losing its disk loses
everything.

:::caution
Keep `secrets.age` and an identity for it somewhere other than the cluster. Restoring needs the
config repo, the bundle, and access to the backups bucket.
:::

## What happens

- The Postgres primary archives WAL continuously, and takes base backups on `base_backup`. After a
  failover the new primary takes over.
- After each base backup, older ones beyond `retain_full` are deleted.
- A node doesn't take base backups into a store that holds another database's backups, so a new
  cluster pointed at an old cluster's store can't delete them.

```sh
anastroctl cluster backup status          # base backups in the store, and WAL archiving on the primary
anastroctl cluster backup now             # a base backup now
```

Alerts: `BaseBackupMissed` (none in the store, or the next one is an hour late) and
`WalArchiveStalled` (archiving has failed for 5 minutes).

## Verify

With `[backup.verify] enabled`, on `schedule`, a node (the first replica by name, else the primary)
restores the newest base backup and its WAL into a scratch Postgres, then checks it: it recovers,
`amcheck` finds no corrupt index or table, every table's row count is within 10% (or 100 rows) of
the live database's, and its newest event is recent. The scratch instance is then dropped; it never
writes to the store.

```sh
anastroctl cluster backup verify             # now, on the node it would pick
anastroctl cluster backup verify -n cp3
```

A failure raises `BackupVerifyFailed` until a verification passes.

## Restore to a point in time

```sh
anastroctl cluster backup restore -n cp1 --target-time 2026-11-02T13:55:00Z
anastroctl cluster backup restore -n cp1                # to the end of the archive
```

This **replaces the cluster's database** with the newest base backup finished by the target, plus
the WAL after it. In a 3- or 5-node cluster every node is held while `cp1` restores, then copies the
restored database from it; `cp1` leads. If the restore fails, every node gets its previous database
back. Archiving carries on, on a new timeline, so a later restore can still reach any moment before
or after this one. A target before a Postgres major upgrade restores that major's backups, and the
node runs that major again.

### Workspaces after a restore

The database goes back to the target time, but the workspaces store keeps everything written since.
After a restore, every machine's workspace lease is ended so hosts re-acquire them, and garbage
collection waits until the next pass has reindexed what was uploaded after the target. Snapshots
taken after it become **orphaned**: kept for `orphan_retention`, and adoptable.

```sh
anastroctl cluster fs status                               # is GC waiting for the reindex?
anastroctl cluster fs reindex --since 2026-11-02T13:55:00Z # ask for one by hand
```

## Restore into a new cluster

When every node is gone, install new nodes with the same config repo (with backups on), then:

```sh
anastroctl cluster bootstrap --restore-from backups
anastroctl cluster bootstrap --restore-from backups --target-time 2026-11-02T13:55:00Z -n cp2
```

See [recovery](/operate/recovery/#lose-every-node) for the whole procedure.

## Next

[Upgrades](/operate/upgrades/).
