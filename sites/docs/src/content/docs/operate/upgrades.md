---
title: Upgrades
description: Roll out signed A/B OS upgrades with automatic rollback, and upgrade Postgres major versions online.
sidebar:
  order: 8
---

Anastro upgrades nodes by writing a new signed release into the inactive A/B OS slot and rebooting
into it. If a node fails to come back healthy, it automatically falls back to the previous slot.

## Upgrade the node OS

### From a project release

Nodes installed from a project image upgrade straight from a published release. Name its tag:

```sh
anastroctl cluster upgrade --release v0.0.2
anastroctl cluster upgrade --release v0.0.2 -n cp3   # or test on one replica first
```

Two keys sign along the way:

1. For each architecture, CI publishes `manifest.json` at
   `https://releases.anastro.dev/v0.0.2/<arch>/`. It lists every file of the signed release with
   its GitHub release asset URL, SHA-256, and size. The project's Secure Boot db key signs it into
   `manifest.json.sig`.
2. `anastroctl` asks each node for its architecture, fetches that build's manifest, and checks the
   project's signature against the db certificate built into `anastroctl`. It also checks that the
   manifest is for the tag and architecture you asked for. Then it signs the manifest with your
   operator key, because nodes only take releases signed by one of your `cluster.operator_keys`,
   and sends both to the node.
3. The node checks your signature and downloads each file straight from GitHub, following GitHub's
   redirect to its asset host. Every file must match the manifest's size and hash, and the
   manifest must agree with the release's `SHA256SUMS`. As with any release, the node then checks
   the Secure Boot signature and PCR policy against the keys baked into its own image.

Because nodes only accept a manifest signed by your operator key and verify every hash against
keys baked into their image, the Anastro project can't push a release onto your cluster, and
`releases.anastro.dev` can't alter one. Clusters installed with your own Secure Boot keys won't
accept project releases—use [the self-built flow below](#from-a-release-you-built) instead.

Your machine needs HTTPS access to `releases.anastro.dev`. Nodes need outbound HTTPS to `github.com`
and GitHub's release asset host.

`--releases-url` points `--release` at a mirror with the same `<tag>/<arch>/manifest.json` layout.

### From a release you built

1. [Build and sign a release](/operate/build-images/#releases) with a higher `generation` (signed
   with the same Secure Boot keys as your installer). `version` is just a display label.

2. Serve the release directory over HTTP or HTTPS anywhere your nodes can reach:

   ```sh
   cd release-2 && python3 -m http.server 8000
   ```

3. Roll it out across the cluster (or test on one replica first with `-n`):

   ```sh
   anastroctl cluster upgrade --url http://10.10.0.5:8000 --version 2
   anastroctl cluster upgrade --url http://10.10.0.5:8000 --version 2 -n cp3
   ```

### What a rollout does

`cluster upgrade` updates one node at a time—skipping nodes already on that version and upgrading
the Postgres primary last. For each node:

1. **Drain:** worker nodes live-move their machines elsewhere ([Hosts](/operate/hosts/)). Single
   nodes save running machines to disk across the reboot. Pass `--allow-stop` to stop machines that
   can't live-move instead of stalling the rollout.
2. **Verify and write:** the node checks the operator signature (`SHA256SUMS.sig`, or for
   `--release` the one over the manifest), fetches `SHA256SUMS` and the release artifacts, verifies
   the hashes, Secure Boot certificate, and PCR policy, writes the inactive OS slot, hands off the
   Postgres primary if needed, and reboots.
3. **Verify health and uncordon:** waits for the new boot to be blessed healthy, uncordons the
   node, and continues. If a node falls back to its old version, the rollout halts immediately.

### Health checks and automatic rollback

Each new release gets **three boot attempts**. `machined` only blesses the boot once every service
is active, Secure Boot and `/var` PCR 7 + PCR 11 sealing pass, and (in HA clusters) `etcd-member`
and `postgres-replication` are healthy. If a node isn't healthy within 5 minutes, it reboots; after
three failed attempts, `systemd-boot` automatically boots the previous working slot.

Every node always retains two OS versions: the current one and the previous one. (Older PCR7-only
nodes cannot upgrade in place to PCR 11 production images—reinstall them one replica at a time while
maintaining quorum.)

### Anti-rollback: `(epoch, generation)` and journal guards

- **Monotonic releases:** every production release carries `(epoch, generation)`. Nodes compare them
  lexicographically and reject anything not strictly newer than both the running image and the
  highest blessed release recorded in `/var/lib/anastro-node/release-floor.json`. Raising
  `generation` blocks replaying older releases; raising `epoch` also reseals `/var` so older-epoch
  images can't even unlock the disk.
- **DWFS journal v2 guard:** upgrading a workspace to journal format 2 writes `journal.v2` (saving
  the old file as `journal.v1`) and places a rollback guard at `journal`. An older release that only
  speaks format 1 refuses to mount that workspace rather than silently dropping newer journaled
  edits. Let the newer release checkpoint and flush the workspace before moving back to an older
  release—never delete `journal`, `journal.v1`, or `journal.v2` manually.

:::note[Not yet]
OCI release registries, release channels, and automatic upgrade windows. Only `[upgrade.download]`
rate/size limits are active today.
:::

## Upgrade Postgres to a new major version

When a node OS release bundles a newer Postgres major version alongside the current one, you can
upgrade online with logical replication. The API stays up throughout, pausing writes briefly only
during cutover:

```sh
anastroctl cluster postgres upgrade plan --to 18    # check prerequisites and blockers
anastroctl cluster postgres upgrade start --to 18   # start new major and replicate into it
anastroctl cluster postgres upgrade status          # monitor copy progress, lag, and row counts
anastroctl cluster postgres upgrade cutover         # switch writes to the new major
```

After cutover, the old major replicates in reverse for `postgres.upgrade.rollback_window` (default
`24h`), letting you roll back without losing writes made after cutover:

```sh
anastroctl cluster postgres upgrade rollback   # revert to the old major within rollback_window
anastroctl cluster postgres upgrade finish     # drop the old major early
anastroctl cluster postgres upgrade abort      # cancel before cutover and drop the new major
```

Once `rollback_window` elapses, each node cleans up the old major automatically. Schema migrations
pause during the upgrade and run once it finishes. If the new major doesn't catch up within 30
seconds during cutover, writes stay on the old major so you can retry. In HA clusters, `anastroctl`
coordinates each step across every node.

:::note[Not yet]
Full Postgres 17 → 18 upgrades work end-to-end on single-node clusters. On 3- and 5-node clusters,
backups of the new major begin only after cutover, PITR cannot cross back before cutover, and
failovers mid-upgrade aren't handled yet. Clusters created with `wal_level = replica` must switch to
`logical` first (`plan` prints the steps). `postgres.upgrade.max_write_pause` and `auto_cutover`
aren't wired up yet.
:::

## Next

[Hosts](/operate/hosts/): configure workers, GPU/USB capabilities, drains, and live moves.
