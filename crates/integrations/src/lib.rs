//! Org integrations (§19): the GitHub App's side of GitHub's API, the
//! 1Password resolver (`opd`), remote MCP servers (§19.9), and the envelope
//! encryption their credentials are kept under.

#[cfg(feature = "fake")]
pub mod fake;
pub mod github;
pub mod mcp;
pub mod opd;
pub mod seal;
