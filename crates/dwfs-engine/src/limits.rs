//! Authoritative wire and decoded-size limits for untrusted DWFS objects.
//!
//! Production packs are capped at 16 MiB by default. Complete peer objects
//! have always had a 32 MiB ceiling, so readers use that existing envelope
//! for packs and snapshots from every source.

/// Largest complete pack or snapshot accepted from any transport.
pub const OBJECT_WIRE_MAX: u64 = 32 << 20;
pub const PACK_WIRE_MAX: u64 = OBJECT_WIRE_MAX;
pub const SNAPSHOT_WIRE_MAX: u64 = OBJECT_WIRE_MAX;

/// Snapshot component limits. Their sum, including framing, fits in the
/// complete-object ceiling.
pub const SNAPSHOT_HEADER_MAX: usize = 64 << 10;
pub const SNAPSHOT_MANIFEST_MAX: usize = 16 << 20;
pub const SNAPSHOT_BODY_MAX: usize = 15 << 20;

/// The plaintext pack index may consume at most half of a complete object.
pub const PACK_INDEX_MAX: u64 = 16 << 20;

/// Ciphertext entry limits derived from the formats the writer produces.
pub const BLOCK_CIPHERTEXT_MAX: u64 = crate::model::BLOCK_SIZE + crate::crypto::TAG_LEN as u64;
/// Nodes normally end at 64 KiB. The final record may cross that boundary,
/// so keep a bounded compatibility allowance for existing large records.
pub const NODE_CIPHERTEXT_MAX: u64 = 1 << 20;

/// Decoded metadata counts. Wire-size limits are the first bound; these caps
/// also constrain downstream hash maps and database arrays.
pub const MANIFEST_ENTRIES_MAX: usize = 400_000;
pub const SNAPSHOT_PREFETCH_MAX: usize = 65_536;

/// Complete authenticated trees are checked before any operation may use
/// them. These limits bound that admission pass even when a lineage key
/// holder deliberately constructs a tree with one tiny entry per node.
pub const SNAPSHOT_TREE_NODES_MAX: usize = 262_144;
pub const SNAPSHOT_TREE_ENTRIES_MAX: usize = 4_194_304;
