//! The guest side of a machine (§2.3, §14): `anastro-guest`, run by the
//! guest image's init in every microVM, serves [`agent_proto::guest`] on
//! vsock. Its init mode ([`init`]) is PID 1 itself: it mounts the root as an
//! overlay, the workspace from virtiofs, and keeps the agent running.
//!
//! [`files`] saves what a person edited in the web UI (§13.11), and
//! [`browser`] runs the machine's headless Chromium (§15.3).
//! [`host`] is what programs in the machine ask its host agent for: git
//! credentials and saving secrets (§19); [`gateway`] carries their calls to
//! the inference gateway (§17.4). [`session`] keeps commands and
//! terminals across the host's connections (§9.6). [`testvm`] boots the guest
//! image under Cloud Hypervisor for tests.

pub mod browser;
pub mod containment;
pub mod files;
pub mod gateway;
pub mod host;
mod response;
pub mod session;
pub mod term;
pub mod testvm;
pub mod text;
#[cfg(unix)]
pub mod workspace_io;
#[cfg(unix)]
pub mod workspace_root;

#[cfg(unix)]
pub mod agent;
#[cfg(target_os = "linux")]
pub mod init;

pub use anastro_agent_proto as agent_proto;

pub mod git;
