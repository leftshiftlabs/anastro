//! DWFS frontends (§13.15): how a [`anastro_dwfs_engine::Volume`] reaches
//! the kernel. On Linux, [`fuse`]: a FUSE mount per machine on the host,
//! which `virtiofsd` exports into the microVM. The macOS NFSv3 loopback
//! server is in [`nfs`].

#[cfg(target_os = "linux")]
pub mod fuse;

pub mod nfs;

mod mount_policy;
