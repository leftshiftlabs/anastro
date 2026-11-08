//! Org integrations (§19): the GitHub App's side of GitHub's API, the
//! 1Password resolver (`opd`), and the envelope encryption their credentials
//! are kept under.

#[cfg(feature = "fake")]
pub mod fake;
pub mod github;
pub mod opd;
pub mod seal;
