//! The DWFS control plane (§13): the catalog behind `dwfs/1` (leases,
//! epochs, the head CAS, locations), lease tokens, and the keyless GC,
//! repacking and usage accounting `schedd` runs.
//!
//! - [`catalog`]: operations `apid` serves to runners (§13.10), and the ones
//!   the machine scheduler calls (workspaces, branches, grants, fencing).
//! - [`token`]: lease tokens, for `apid` to sign and `keyd` and runners to
//!   verify (§13.13).
//! - [`gc::run_once`]: one GC pass (§13.12); [`restore`]: restores and orphan
//!   adoption (§13.14).
//! - [`format`]: the plaintext parts of snapshot objects and packs.
//! - [`store`]: what DWFS needs from the workspaces store (§12), and
//!   [`config`]: how `apid` and `schedd` get it from the node's config.

pub mod catalog;
pub mod config;
pub mod format;
pub mod gc;
pub mod ids;
pub mod mark;
pub mod repack;
pub mod restore;
pub mod store;
pub mod token;
pub mod workstation;

pub use ids::{ObjectId, PackId, SnapshotId};
