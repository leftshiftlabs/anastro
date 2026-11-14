---
title: Upgrades
description: Roll a new OS release across the cluster with automatic rollback, and move Postgres to a new major version online.
sidebar:
  order: 8
---

Nodes upgrade by writing a new release into their spare OS slot and rebooting into it. A node that
doesn't come back healthy falls back to the version it had. This page covers OS upgrades and
Postgres major upgrades.

## Upgrade the OS

1. [Build and sign a release](/operate/build-images/#releases) with a higher signed generation, and
   the same Secure Boot keys as the installer. `version` is only a label.

2. Serve the release directory over HTTP or HTTPS from somewhere every node can reach, for
   example:

   ```sh
   cd release-2 && python3 -m http.server 8000
   ```

3. Roll it out:

   ```sh
   anastroctl cluster upgrade --url http://10.10.0.5:8000 --version 2
   anastroctl cluster upgrade --url http://10.10.0.5:8000 --version 2 -n cp3   # one node
   ```

`upgrade` goes one node at a time, the Postgres leader last, and skips nodes that already run the
version. For each node it:

1. Drains it: its machines live-move to other hosts (see [hosts](/operate/hosts/)). A node without
   the worker role isn't drained, and a single node saves its machines across the reboot instead.
2. Asks it to upgrade. The node downloads `SHA256SUMS`, `SHA256SUMS.sig` and the release's files,
   and refuses the release unless one of its `cluster.operator_keys` signed it and every file
   matches. It writes the release into its inactive slot, hands off the Postgres primary if it holds
   it, and reboots.
3. Waits for it to come back on a completed boot, uncordons it, and moves to the next node.

If a node comes back on the old version, the rollout stops. `--allow-stop` lets a machine that
can't move be stopped (it resumes on next use) rather than hold the rollout.

### Health gating and rollback

A new version boots with three tries. `machined` marks the boot good only once the node is healthy:
every service up and, in a 3- or 5-node cluster, its etcd member sees a leader and its Postgres
replicates without falling far behind (`etcd-member` and `postgres-replication` in
`anastroctl node status`). Secure Boot is required by default. Production images also require a
signed PCR 11 epoch policy and a `/var` token bound to PCR 7 and PCR 11. A node that isn't healthy
within 5 minutes reboots; after three tries, systemd-boot boots the version before.

PCR7-only nodes cannot upgrade in place. Reinstall one replica at a time from a signed production
installer, keep quorum, and let data return from peers and backups.

Each node keeps two versions: the one it runs and the one before.

### Release freshness and downgrades

Every production image and signed release has an `epoch` and `generation`. Nodes compare them
lexicographically. A candidate must be newer than both the immutable running-image value and the
highest healthy, blessed release recorded on that node. Equal values are replay attempts, even if
the artifacts differ. Raise `generation` for each release in an epoch. A higher epoch may restart
at generation 1.

After `anastro-healthy` passes and `systemd-bless-boot` succeeds, the node records the tuple,
version, and booted UKI hash in `/var/lib/anastro-node/release-floor.json`. It writes a root-owned
0600 temporary file, syncs it, renames it over the old state, and syncs the directory. A malformed,
symlinked, replaced, or weaker state fails closed. A crash before blessing leaves the old floor; a
crash after blessing retries the idempotent write on the next boot. The immutable image value means
restoring an older state file cannot lower the running node's floor.

The floor is on the mutable `/var` disk, not in TPM NV storage. An unprivileged process cannot
change it. Root, physical disk rollback, or reinstalling an older signed image and its old `/var`
snapshot remain outside this boundary. Reinstall from the intended current installer; a new or
wiped node starts from that image's immutable tuple.

A higher epoch also reseals `/var`, so no release from an earlier epoch can open it. Raise the epoch
for a security boundary that must also be enforced during unseal. Ordinary releases raise only the
generation.

DWFS journal format 2 has its own local pathname, `journal.v2`. On first open, the writer keeps the
previous contents in `journal.v1` and replaces the old `journal` pathname with a rollback guard.
That replacement is the format commit point. A crash before it leaves `journal` authoritative and
the migration restarts; a crash after it leaves `journal.v2` authoritative. A release that only
understands format 1 then refuses to mount that local workspace instead of mounting the last
snapshot and discarding newer journaled changes. Run the newer release to recover or checkpoint
the workspace before moving it to an older writer. Do not delete `journal`, `journal.v1`, or
`journal.v2` to force a rollback.

:::note[Not yet]
Releases come from a URL you serve; there's no registry, release channel, or automatic upgrade
window. `[upgrade.download]` controls the active download limits, but the other `[upgrade]`
settings are not used.
:::

## Upgrade Postgres to a new major version

An image that offers a new Postgres major ships both versions. The upgrade runs the new major
beside the old one, replicates into it, and moves writes over in a short cutover; the API stays up,
and requests during the cutover wait rather than fail.

```sh
anastroctl cluster postgres upgrade plan --to 18     # what would stop it
anastroctl cluster postgres upgrade start --to 18    # build the new major and replicate into it
anastroctl cluster postgres upgrade status           # tables copied, lag, row-count mismatches
anastroctl cluster postgres upgrade cutover          # move writes to the new major
```

After the cutover the old major follows the new one, so you can go back without losing anything
written since:

```sh
anastroctl cluster postgres upgrade rollback         # within postgres.upgrade.rollback_window
anastroctl cluster postgres upgrade finish           # drop the old major now
anastroctl cluster postgres upgrade abort            # before cutover: drop the new major
```

Each node finishes on its own once `rollback_window` (default `24h`) has passed since the cutover.
Schema migrations are held back for the whole upgrade and run once it's over. If the new major
doesn't catch up within 30 seconds at cutover, the old one takes writes again and you can retry.

In a 3- or 5-node cluster, `anastroctl` runs each step on every node.

:::note[Not yet]
Single-node clusters upgrade from 17 to 18 fully. In a 3- or 5-node cluster, the new major isn't
backed up until it takes writes, a restore can't go to a moment before the cutover, and a failover
during the upgrade isn't handled. A cluster created with `wal_level = replica` needs moving to
`logical` first; `plan` says how. `postgres.upgrade.max_write_pause` and `auto_cutover` aren't used
yet.
:::

## Next

[Hosts](/operate/hosts/): drains, cordons and live moves.
