# Durable workspace filesystem design

Implementation reference: `17fab419`, reviewed 2026-12-02.

DWFS gives each Anastro machine a workspace that can be checkpointed, resumed on another host, forked, and restored to an earlier state. Applications use ordinary filesystem operations. The runner journals changes locally, seals them into immutable encrypted snapshots, and uploads their data to the configured object store.

The central design choice is to separate local durability from portability. A successful `fsync` protects work on the runner's disk. A successful checkpoint records an atomic filesystem snapshot and advances its branch in Postgres. A snapshot becomes **Portable** only after the runner finishes its ordered replication protocol. Losing a runner before that point can lose the latest work if its disk cannot be recovered.

This document describes the current implementation. The broader [specification, section 13](spec.md#13-workspace-filesystem-dwfs) also contains proposed behavior and older implementation notes. In particular, current checkpoint commits publish snapshot metadata before the catalog transaction, and peer transport and hedged reads are implemented.

## 1. Scope and guarantees

DWFS persists the machine's workspace, not its entire operating-system disk or process memory. VM migration coordinates those other resources separately. A filesystem checkpoint is crash-consistent: it captures a coherent filesystem cut, but does not coordinate an application's multi-file transaction. A database still needs its own recovery protocol.

| Boundary | What success establishes | What remains dependent on the runner |
| --- | --- | --- |
| Buffered write | The live filesystem accepted the change; kernel or engine buffers may still hold it | Unsynced data and metadata |
| `fsync` / synchronous NFS commit | Required local data and journal state have been flushed | All data not replicated elsewhere |
| Local seal | Immutable packs and a snapshot exist locally, with a durable journal commit point | Unuploaded packs; possibly an uncommitted catalog update |
| Checkpoint response | Snapshot metadata is published; the branch-head update and optional thread checkpoint link committed | Bulk packs can still be local only |
| Portable | Ordered replication completed and the catalog admitted the snapshot as Portable | No source-runner dependency for that snapshot's shared files |

Portable is relative to the configured store. R2, S3, cluster-hosted Garage, and a single-node local store have different failure domains. Portable on a local store does not protect against losing that node's disk. Peers can carry a handoff, but a peer copy alone never makes a snapshot Portable.

DWFS permits one writer per branch, with any number of authorized read-only snapshot readers. Forks create independent writable branches. Branch merging is outside the current design.

Sources: [runner checkpoint and replication](../crates/dwfsd/src/runner.rs), [local sealing](../crates/dwfs-engine/src/seal.rs), [store configuration](../sites/docs/src/content/docs/operate/storage.md).

## 2. Components and trust boundaries

```mermaid
flowchart TB
    App["Guest application"] -->|virtio-fs and FUSE| Runner["dwfsd / engine"]
    Runner <--> Local[("Local journal<br/>and pending packs")]
    Runner <--> Store[("Workspace<br/>object store")]
    Runner -->|unwrap keys| Key["keyd"]
    Runner <-->|leases and CAS| API["apid"]
    API --> PG[("Postgres catalog")]
    GC["schedd<br/>GC and repacking"] --> PG
    GC --> Store
    class App,Runner runner
    class Key,API,GC,PG control
    class Local local
    class Store durable
    classDef runner fill:#eaf2fb,stroke:#7e9dbb,color:#18354c
    classDef control fill:#efedfa,stroke:#9b91bf,color:#3c355e
    classDef durable fill:#e8f4ee,stroke:#78a68f,color:#1d5039
    classDef local fill:#fff4df,stroke:#c6a367,color:#6b4b1b
```

`dwfs-engine` owns filesystem semantics, the metadata tree, encryption, the journal, and sealing. `dwfs-frontends` translates kernel requests through Linux FUSE or macOS loopback NFSv3. `dwfsd` manages mounts, leases, checkpoint commits, peer transfers, and upload retries. Workstation mounts reuse this engine and runner machinery through `anastroctl`.

On Linux, the host mounts FUSE and `virtiofsd` exports it into the guest at `/workspace`. Keys remain on the host. The guest receives file contents through its filesystem. The host agent forwards control and key requests using its enrolled iroh identity; `dwfsd` does not create a competing endpoint with that identity.

`apid` and the catalog decide who may write and which snapshot is current. `schedd` maintains retention and storage. These services can inspect object identifiers and reference manifests without decrypting file contents. `keyd` is a separate service with access to the encryption hierarchy, although it shares control-plane hardware.

The store holds bulk data. Postgres holds mutable coordination state, including branch heads, epochs, grants, leases, object locations, snapshot states, pins, and retention roots. Keeping these roles separate lets a runner read file data without routing it through the API.

Sources: [crate boundaries](../crates/dwfs-engine/src/lib.rs), [runner](../crates/dwfsd/src/runner.rs), [frontends](../crates/dwfs-frontends/src/lib.rs), [catalog](../crates/dwfs-control/src/catalog.rs).

## 3. Persistent data model

An org is the security and block-deduplication boundary. A workspace belongs to an org. A lineage groups a workspace and its forks under one metadata key. Each branch is a mutable pointer to an immutable snapshot, identified in the API as `fs_id`.

```mermaid
flowchart TB
    S1["Snapshot A<br/>Previous version"] ~~~ S2["Snapshot B<br/>Current branch head"]
    S2 -->|parent| S1
    S1 --> R1["Metadata root A"]
    S2 --> R2["Metadata root B"]
    R1 --> Shared["Shared subtree<br/>Unchanged files and blocks"]
    R2 --> Shared
    R2 --> New["New subtree<br/>Changed files and blocks"]
    Shared --> Pack1[("Existing encrypted packs")]
    New --> Pack2[("New encrypted packs")]
    class S1,R1 runner
    class S2,R2 control
    class Shared,Pack1 durable
    class New,Pack2 local
    classDef runner fill:#eaf2fb,stroke:#7e9dbb,color:#18354c
    classDef control fill:#efedfa,stroke:#9b91bf,color:#3c355e
    classDef durable fill:#e8f4ee,stroke:#78a68f,color:#1d5039
    classDef local fill:#fff4df,stroke:#c6a367,color:#6b4b1b
```

File contents use fixed 64 KiB blocks. Fixed offsets make partial database-page writes predictable. Files up to 4 KiB fit inside their inode records; sparse holes need no stored block. Up to four block references fit in an inode, and larger files use separate block-map records.

Metadata uses a persistent prolly tree, a B-tree whose node boundaries depend on content. New snapshots share unchanged subtrees. Its records include inodes, directory entries, a Unicode normalization index, extended attributes, and block maps. Hardlinks point to the same inode, so writes through either name see the same contents.

| Identifier | Construction and purpose |
| --- | --- |
| Block ID | Keyed BLAKE3 of plaintext, with an org-derived key; equal blocks deduplicate within the org |
| Node ID | BLAKE3 of encrypted node bytes |
| Pack ID | BLAKE3 of the complete pack |
| Snapshot ID | Hash derived from parent, epoch, format, manifest, and encrypted snapshot body |

Blocks and metadata nodes travel in packs rather than separate storage objects. Pack indexes expose entry kinds, IDs, offsets, and lengths. Snapshot objects contain a plaintext header and reference manifest plus an encrypted body holding the tree root and workspace identity. The manifest records node additions/removals and net block-reference changes relative to the parent. GC composes these deltas along ancestry; a manifest is not a standalone list of every reachable block.

Objects live under `o/<org>/packs/<pack_id>` and `o/<org>/snap/<snapshot_id>`, below the configured store prefix. A snapshot object's header remains `sealed`; the catalog records later transitions to Portable or Orphaned without rewriting the immutable object.

Sources: [records and block sizing](../crates/dwfs-engine/src/model.rs), [tree](../crates/dwfs-engine/src/tree.rs), [snapshot encoding](../crates/dwfs-engine/src/snapshot.rs), [packs](../crates/dwfs-engine/src/pack.rs).

## 4. Local I/O and recovery

Writes update per-inode data files and an in-memory metadata overlay. The journal records metadata changes and which data-file blocks contain dirty contents. A sync flushes the required data before the journal records that make it recoverable. This ordering prevents durable metadata from pointing to data that was never flushed.

Journal frames carry a length, checksum, and encoded record. Recovery discards an incomplete final frame, but rejects a complete corrupt frame. Version 2 journal migration installs a rollback guard so an older binary fails the mount rather than replaying stale state. Resource limits bound frame sizes, journal growth, and replay work; reserved capacity and replacement-file compaction allow checkpoint recovery after normal mutation admission reaches its limit.

Sealing closes mutation admission, drains admitted writers, and takes the volume write lock. It syncs dirty files again under that boundary, encrypts shared data into packs, updates the persistent tree, writes the snapshot object, and commits the seal through the journal. That second sync matters: a writer may reach the engine after the frontend's earlier flush but before the seal begins.

The read path checks dirty data, decrypted blocks in memory, local packs, and the ciphertext cache before fetching remotely. Block references carry pack hints. If repacking invalidates a hint, the reader consults the catalog's location index.

With peers configured, whole-object reads try a LAN peer first, hedge to the store, and try WAN peers when the store reports the object missing. Complete packs are verified before ranges are used. The direct store range-read path verifies entries through node hashes or authenticated decryption; it does not implement BLAKE3 range proofs. Read-only runners verify block AEAD tags using the keys in the tree. Writers also have the org key needed to recompute block IDs.

Runner state normally lives at `/var/lib/anastro-vms/dwfs` for `dwfsd`. Keep its volume journals and pending packs until recovery or handoff finishes. Dirty data and local-layer files are plaintext at the DWFS layer; the ciphertext cache and sealed packs are encrypted. Host disk encryption is a separate protection.

Sources: [journal](../crates/dwfs-engine/src/journal.rs), [seal ordering](../crates/dwfs-engine/src/seal.rs), [volume](../crates/dwfs-engine/src/volume.rs), [remote reads](../crates/dwfs-engine/src/remote.rs).

## 5. Checkpoint and replication protocol

```mermaid
sequenceDiagram
    participant D as Runner and agents
    participant O as Object store
    participant C as Catalog
    rect rgb(234, 242, 251)
        Note over D,C: Checkpoint request waits for this phase
        D->>D: Flush guest and frontend, seal locally
        D->>O: Publish snapshot metadata
        D->>C: Commit with parent, epoch and thread link
        C->>O: Verify stored snapshot
        C->>C: Check lease, atomically update head and link
        C-->>D: Checkpoint committed, return fs_id
    end
    rect rgb(232, 244, 238)
        Note over D,C: Background replication, parent before child
        D->>O: Upload missing encrypted packs
        D->>C: Register verified pack locations
        D->>C: MarkPortable
        C->>C: Recheck identity, lease and Portable parent
        C-->>D: Portable
    end
```

For a microVM, the host first asks the guest to flush its virtio-fs mount. A timeout fails the checkpoint. `dwfsd` then flushes its own frontend and calls `Volume::checkpoint`.

Before advancing the branch, the runner publishes the snapshot object. This includes its manifest and encrypted root description, but not necessarily the packs the root needs. `CommitSnapshot` reads and verifies that stored object, then binds its identity to the lease check, branch-head compare-and-swap, and optional thread checkpoint link in one Postgres transaction. The expected parent prevents competing history updates; the epoch prevents an obsolete writer from committing.

The caller receives `fs_id` after that commit. Writes are journaled locally, but an acknowledged checkpoint requires object-store metadata publication and the control plane. It does not wait for the bulk-data upload backlog.

The replication loop uploads missing packs, registers their locations, and requests `MarkPortable`. Location registration authenticates stored pack entries and coordinates with GC through row locks. Portable admission checks the committed snapshot's verified identity, active ownership, and Portable parent. Children become Portable in order, so an uploaded child cannot bypass an unreplicated ancestor.

An unchanged checkpoint reuses the existing head and can still attach a thread link. Lost responses and restarts are handled through content-addressed objects and idempotent catalog operations. A restarted runner retries locally sealed but uncommitted snapshots oldest first, then resumes replication for committed snapshots that are not Portable. Those seals can predate the runner's current lease, as when a single-node control plane reboots with the runner: the catalog accepts a snapshot sealed at an earlier epoch if the same runner has held every RW lease on the branch since, with no fence in between.

Sources: [`checkpoint_locked`, `commit`, and `replicate`](../crates/dwfsd/src/runner.rs), [`publish_snapshot` and `upload`](../crates/dwfs-engine/src/store.rs), [catalog admission](../crates/dwfs-control/src/catalog.rs).

## 6. Writer ownership, moves, and forks

An RW lease belongs to a branch and an enrolled runner. Acquisition locks the branch row and advances its epoch. Every commit must match the current lease and epoch, apart from the restart case in section 5. Defaults are a 60-second lease, renewal every 15 seconds, and write pause after 30 seconds without a successful renewal. The host pauses its machine when the mount pauses. A fenced mount remains read-only and rejects further checkpoints.

An explicit lease release and an expired lease have different meanings. A clean release follows completed uploads or an acknowledged peer handoff. A different runner taking over an expired, unreleased lease rewinds to the latest Portable ancestor and marks skipped snapshots Orphaned. Same-runner recovery can use its surviving local state. Workstation recovery reservations add stricter guards against discarding an interrupted writer's files.

```mermaid
flowchart TB
    Head["Final committed head<br/>Source still owns the writer"]
    Head --> Upload["Upload to object store<br/>until Portable"]
    Head --> Stage["Target fetches tree, blocks<br/>and pending upload inputs"]
    Stage --> Verify["Target verifies and fsyncs<br/>then acknowledges"]
    Upload --> Release["Source releases lease"]
    Verify --> Release
    Release --> Target["Target acquires new epoch<br/>and mounts the same head"]
    Target --> Duty["Target completes<br/>inherited upload duty"]
    class Head runner
    class Upload,Duty durable
    class Stage,Verify local
    class Release,Target control
    classDef runner fill:#eaf2fb,stroke:#7e9dbb,color:#18354c
    classDef control fill:#efedfa,stroke:#9b91bf,color:#3c355e
    classDef durable fill:#e8f4ee,stroke:#78a68f,color:#1d5039
    classDef local fill:#fff4df,stroke:#c6a367,color:#6b4b1b
```

A graceful move stops the source machine, checkpoints it, and uses one of the two safe handoff paths. Peer staging requires a transfer reader authorized for the scheduled target and current head. The target materializes the head and copies the inputs needed to upload the unportable chain before acknowledging. If staging fails, the source keeps upload duty and falls back to the Portable path.

A live move coordinates this handoff with VM memory and device-state transfer. It uploads in advance, seals the final filesystem state during the switchover pause, and mounts the target under a new epoch before completing the move. The source's `local` layer and unsealed journal tail travel over the migration stream as well: the host agent copies the branch's local state while the machine runs, then sends the changed data-file blocks and the journal's tail during the pause. The target stages them and the mount resumes them. A target that doesn't advertise support, or an incomplete copy, mounts the head with an empty local layer. DWFS alone does not migrate process memory. Current `virtiofsd` migration uses paths; unlinked-but-open files can fail in the guest after a move. File-handle migration remains future work.

A restore or fork creates a branch rooted at a retained snapshot. It shares immutable tree nodes and blocks, then diverges as writes create new objects. A remount clears stale kernel caches. The original branch's data remains subject to its retention policy.

Sources: [lease acquisition and rewind](../crates/dwfs-control/src/catalog.rs), [handover, unmount and local-state export](../crates/dwfsd/src/runner.rs), [peer staging](../crates/dwfsd/src/peer.rs), [workstation reservations](../crates/dwfs-control/src/workstation.rs).

## 7. What belongs in a snapshot

| Layer | Survives daemon restart | Travels in snapshots | Examples |
| --- | --- | --- | --- |
| `shared` | Yes | Yes | Source, documents, `.dwfs.toml` |
| `local` | Yes, on the same runner state; live moves copy it to the target | No | Dependency directories, build output, declared secret files |
| `ephemeral` | No | No | Sockets, FIFOs, unlinked open files |
| `platform:<key>` | Reserved | Not implemented | Future platform-specific caches |

`.dwfs.toml` controls exclusions, rebuild hooks, secret declarations, and services. Common regenerable directories such as `node_modules/`, `.venv/`, and `target/` are local by default. A rename across a layer boundary reclassifies the inode or subtree. Hardlinks cannot cross layers. Declared secret paths stay local even if another rule would include them.

Names are case-sensitive and byte-exact. A normalization index supports Unicode lookup while rejecting conflicting normalized spellings. Ownership is the mounting user rather than persisted UID/GID identity; privileged mode bits and device nodes are not supported. These choices make the same shared snapshot usable across Linux and macOS, but do not reproduce every native filesystem feature.

Sources: [workspace rules](../crates/dwfs-engine/src/workspace.rs), [names](../crates/dwfs-engine/src/names.rs), [volume semantics](../crates/dwfs-engine/src/volume.rs).

## 8. Encryption and authority

The DWFS root key protects each org's key-encryption key, or KEK. The org KEK wraps an Org Chunk Key, or OCK, and each lineage's Lineage Metadata Key, or LMK.

| Key | Recipient | Purpose |
| --- | --- | --- |
| Org KEK | Key provider only | Wrap OCK and LMKs |
| OCK | RW lease holders | Derive block IDs and per-block encryption keys |
| LMK | Authorized RW and RO lease holders | Encrypt/decrypt metadata and snapshot bodies |

Encrypted metadata stores the block keys needed to read files. Therefore RO mounts need the LMK without receiving the OCK. Blocks and metadata use AES-256-GCM; deterministic content addressing permits reuse of identical content within the intended key scope.

`keyd` checks the signed lease token and its bound runner identity before unwrapping keys. Runners receive temporary org-scoped read credentials and object-specific presigned upload URLs. Store administration and deletion credentials stay with control-plane services.

Encryption hides file contents and names from object storage and the keyless catalog, but does not hide object sizes, identifiers, reference relationships, or timing. Revocation prevents future authorized operations; it cannot retract plaintext or keys already obtained by a runner. A fully compromised control-plane host can also compromise the built-in key provider. Org-wide key destruction is the crypto-shredding boundary: deleting an org shreds its KEK at once and leaves GC to collect `o/<org>/`, and old key copies remain recoverable from backups until those expire.

Sources: [engine crypto](../crates/dwfs-engine/src/crypto.rs), [key provider](../crates/keyd/src), [lease tokens](../crates/dwfs-control/src/token.rs).

## 9. Retention, repacking, and database restore

GC starts from branch heads and history policy, user pins, active leases, retained thread checkpoint links, external retain sets, and orphans inside their retention window. These roots protect reachable data, including data shared with forks. Deleting one workspace does not free blocks another retained snapshot still uses.

`schedd` reads plaintext reference manifests to mark live IDs without decrypting the tree. It repacks sparse or small old packs by copying live ciphertext entries, updates locations transactionally, and marks old packs superseded. Readers recover from stale pack hints through the location index.

Unreferenced packs pass through a grace period, then a tombstone delay before physical deletion. Defaults are 24 hours of grace and seven days of deletion delay. Pins, location registration, orphan adoption, and deletion coordinate through database locks. A snapshot that has already fallen outside the retained set cannot simply be pinned back into existence; recovery must verify the objects still exist.

Postgres point-in-time recovery rewinds branch heads and thread checkpoint links together, while the object store still contains later objects. Restore advances epochs, expires leases, and pauses collection for reindexing. Reindexing rebuilds pack locations and finds recoverable orphan snapshots from the store. The configured PITR window must not exceed the GC deletion delay, so a restored catalog can still find objects referenced at its recovery point. HA configurations also require synchronous Postgres replication for DWFS coordination.

Sources: [GC](../crates/dwfs-control/src/gc.rs), [marking](../crates/dwfs-control/src/mark.rs), [repacking](../crates/dwfs-control/src/repack.rs), [restore/reindex](../crates/dwfs-control/src/restore.rs).

## 10. Failure behavior and implementation limits

| Failure | Expected behavior |
| --- | --- |
| Daemon crash after local sync | Replay surviving journal and data files; retry seals and replication |
| Metadata publication or catalog unavailable | Checkpoint fails or remains pending locally; ordinary writes eventually pause if the lease cannot renew |
| Bulk upload stalled after checkpoint commit | Head stays Sealed; runner retains upload duty and retries; `PortabilityLagHigh` fires once a machine's oldest unportable snapshot is 15 minutes old |
| Commit response lost | Retry the content-addressed snapshot and catalog operation |
| Source disk lost before Portable | Different-runner takeover uses the last Portable ancestor; newer local-only bytes are unavailable |
| Old writer returns after takeover | Its epoch cannot advance the head; surviving orphan data requires explicit recovery |
| Peer handoff fails verification or flush | No successful handoff acknowledgement; source retains upload duty |
| Corrupt complete journal frame or invalid object | Reject it rather than silently continue with unverified state |
| Catalog restored to an earlier time | Fence writers and reindex before GC resumes |

The current design trades checkpoint latency and background upload lag against remote durability. Sealing still holds the volume write lock while building a dirty snapshot. Missing cached data can make synchronous filesystem requests wait on the network. Complete-object verification in the peer path can fetch more than the requested file range.

Remaining implementation limits include engine-level encryption of dirty/local files, FUSE passthrough, per-platform snapshot layers, AppleDouble translation, and file-handle-based VM filesystem migration. Native macOS kernel mount and FSEvents behavior remain hardware validation gates. Target checkpoint latency figures in the broader specification are goals, not measured guarantees for arbitrary workloads.

Existing validation is organized around the boundaries above:

- [Engine model and recovery tests](../crates/dwfs-engine/tests/volume.rs) cover sync, restart, snapshots, layers, shared blocks, repacking, and concurrent checkpoints.
- [Runner tests](../crates/dwfsd/tests/runner.rs) cover ordered uploads, restart commit recovery, fencing, renewal stalls, handover, and detach failures.
- [Catalog tests](../crates/dwfs-control/tests/catalog.rs) cover verified object admission, identity changes, location registration, and Portable transitions.
- [Property tests](../crates/dwfs-control/tests/invariants.rs) exercise lease sequences and GC preservation of referenced packs.
- [GC tests](../crates/dwfs-control/tests/gc.rs) cover pins, deletion, repacking, restore, and orphan adoption; [FUSE tests](../crates/dwfs-frontends/tests/fuse.rs) exercise a real kernel mount.

These are references to existing tests, not a claim that the test suites were rerun for this document.
