//! DWFS frontends (§13.15): how a [`anastro_dwfs_engine::Volume`] reaches
//! the kernel. On Linux, [`fuse`]: a FUSE mount per machine on the host,
//! which `virtiofsd` exports into the microVM. The macOS NFSv3 loopback
//! server is in [`nfs`].

#[cfg(target_os = "linux")]
pub mod fuse;

#[cfg(not(target_os = "ios"))]
pub mod nfs;

#[cfg(not(target_os = "ios"))]
mod mount_policy;
