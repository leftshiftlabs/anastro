//! The DWFS engine (§13): the runner-side core of the workspace filesystem,
//! used by `dwfsd` and its frontends (FUSE on Linux, NFSv3 on macOS).
//!
//! - [`ids`], [`crypto`]: content addressing and the key hierarchy (§13.3,
//!   §13.13), with [`crypto::KeyProvider`] as the seam for `keyd`.
//! - [`tree`]: the prolly tree holding all metadata; [`model`]: its keys
//!   and records.
//! - [`pack`]: packfiles and keyless repacking (§13.8).
//! - [`snapshot`]: snapshot objects and ref manifests, readable by the
//!   keyless control plane.
//! - [`volume`]: a mounted branch or snapshot and its filesystem API (§13.4
//!   to §13.7); [`seal`]: checkpoints.
//! - [`store`], [`remote`]: the runner's local packs and cache, and the
//!   workspaces object store (§12).
//! - [`workspace`]: `.dwfs.toml` and layer rules (§13.5).
//! - [`browse`]: snapshots read by path, and diffs between them (§13.11).
//! - [`transfer`]: a branch's local state, carried in a live move (§13.7).

pub mod browse;
pub mod crypto;
mod data;
pub mod error;
pub mod ids;
mod journal;
pub mod limits;
pub mod model;
pub mod names;
pub mod pack;
pub mod remote;
pub mod seal;
pub mod snapshot;
pub mod store;
pub mod transfer;
pub mod tree;
pub mod volume;
pub mod workspace;

pub use error::{Errno, Error, Result};
pub use seal::Sealed;
pub use volume::{
    Attr, DirEntry, Mode, Owner, RenameFlags, SetAttr, Volume, VolumeOptions, XattrSet,
};
