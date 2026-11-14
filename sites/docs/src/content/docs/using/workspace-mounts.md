---
title: Workspace mounts
description: Read a snapshot locally or take exclusive ownership of a stopped machine's workspace for editing.
sidebar:
  order: 12
---

Mount a machine's workspace on your workstation to use local tools against its files. Mounts
require an enrolled device, access to the machine's project, and an S3 or R2 workspace store.
A node-local store cannot serve a workstation mount. Linux uses FUSE; macOS uses loopback NFS.
Native macOS kernel-mount and FSEvents verification remains a hardware test gate.

## Read a snapshot

Create an empty mount directory outside `/Volumes` and run:

```sh
mkdir -p ~/anastro-workspace
anastroctl cluster fs mount <machine> ~/anastro-workspace
```

The default is the machine's current committed snapshot. To select an earlier one:

```sh
anastroctl cluster fs mount <machine> ~/anastro-workspace --snapshot <fs_id>
```

The snapshot must be **Portable**, meaning its files have reached object storage. This mount is
read-only, so the machine can keep working. Leave the CLI running while you use it and press
Ctrl-C to unmount. If project access or the grant is revoked, the mount loses access.

## Edit the live workspace

Writable takeover requires project editor access and explicit confirmation using the machine's
UUID, even if you select the machine by name:

```sh
anastroctl machine get <machine>
anastroctl cluster fs mount <machine> ~/anastro-workspace \
  --write --confirm 'take over <machine UUID>'
```

Anastro stops the machine and waits for its previous writer to finish and upload its checkpoint.
The workstation then owns the branch exclusively. The machine cannot resume or move while this
writer is active. An expired lease alone is not enough to take over files that are still waiting
for upload.

When finished, close programs using the directory and press Ctrl-C. The CLI detaches the
filesystem, takes the final checkpoint, uploads it and releases the reservation. The machine
stays stopped until you run `anastroctl machine resume <machine>` or use it again.

## Recover an interrupted mount

Keep `~/.cache/anastro/dwfs` on the workstation that owned the writer. It contains the journal
and packs needed to finish an interrupted upload. Rerun the writable mount on that workstation
and let recovery finish before resuming the machine.

If unmounting fails because a program still has files open, the CLI keeps the writer alive.
Close those files and press Ctrl-C again to retry. Do not delete its state directory to clear
the error. Recovery guards keep machine cleanup and another writer from discarding these files.

See [Machines](/using/machines/#snapshots-and-history) to pin a snapshot, and
[Object storage](/operate/storage/) for upload durability and garbage collection.
