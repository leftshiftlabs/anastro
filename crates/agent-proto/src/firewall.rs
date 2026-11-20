//! What the package firewall turned away for a machine
//! (`docs/package-firewall.md`): from the egress proxy to its host agent,
//! one JSON line each, and from the host agent to `apid`
//! (`POST /v1/agent/machines/{id}/package-refusals`), which keeps it as the
//! machine's `machine.package_refused` event.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageRefusal {
    pub machine: Uuid,
    /// OSV's name for it: `npm`, `PyPI`, `crates.io`, `Go`, `RubyGems`,
    /// `Maven`.
    pub ecosystem: String,
    pub package: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// `refused` (a download, or a package's metadata, turned away) or
    /// `left_out` (a version left out of the package's metadata).
    pub action: String,
    /// `malware`, or `unchecked` (OSV couldn't be reached).
    pub reason: String,
    /// The malware's OSV IDs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ids: Vec<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}
