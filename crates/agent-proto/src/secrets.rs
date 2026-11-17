//! Git credentials and secrets for machines (§19.3, §19.6, §19.7). A machine
//! never holds a long-lived credential: its host agent asks `apid` for each
//! one just in time, on `anastro/agent/1`, authenticated as the host the
//! machine runs on.
//!
//! - `POST /v1/agent/machines/{id}/git-credential`: [`GitCredentialRequest`]
//!   → [`GitCredential`], a GitHub installation token for one repository.
//! - `POST /v1/agent/machines/{id}/secrets`: [`SecretsRequest`] →
//!   [`MachineSecrets`], at every start and resume, and again to revalidate.
//! - `POST /v1/agent/machines/{id}/secrets/save`: [`SaveSecret`] →
//!   [`SecretSaved`], an agent saving a secret it made.
//! - `POST /v1/agent/machines/{id}/inference-token`: [`InferenceTokenRequest`]
//!   → [`MachineInference`], a machine token for the inference gateway
//!   (§17.4), and `/v1/agent/machines/{id}/inference/...`, the gateway's
//!   own requests from inside the machine ([`GATEWAY_PORT`]).
//!
//! Inside the machine, `git-credential-anastro` and `anastro-secret` reach
//! the host agent on vsock port [`HOST_PORT`] (the host's CID): one
//! [`HostRequest`] per connection, answered by one [`HostReply`], framed as
//! the guest protocol is ([`crate::guest`]). Cloud Hypervisor hands those
//! connections to the Unix socket [`host_socket`] beside the machine's vsock
//! socket, so which machine is asking is which socket it came in on.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

/// The host's vsock port for requests from inside a machine.
pub const HOST_PORT: u32 = 1025;

/// The host's vsock port for the inference gateway (§17.4): HTTP/1.1, which
/// the guest agent relays from [`GATEWAY_LISTEN`] and the host agent sends
/// on to `apid` (`/v1/agent/machines/{id}/inference/...`), the gateway's
/// model paths ([`gateway_path`]) plus the scoped Git push and commit broker.
pub const GATEWAY_PORT: u32 = 1026;

/// Where programs in a machine reach the gateway: the guest agent listens
/// here, on the guest's loopback, as machines can't reach the control plane
/// over IP (§2.3).
pub const GATEWAY_LISTEN: &str = "127.0.0.1:7446";

/// GitHub's API host. A request to the gateway for it (the guest's `gh`
/// sends its requests to the gateway with this `Host`) goes on to `apid`'s
/// GitHub proxy, `/v1/agent/machines/{id}/github/...`, which adds the token.
pub const GITHUB_API_HOST: &str = "api.github.com";

/// Which repository a GitHub request without one in its path is for (a
/// GraphQL query): the gateway sets it from the placeholder token the guest's
/// `gh` wrapper gives `gh`, `owner/name`.
pub const GITHUB_REPO_HEADER: &str = "x-anastro-github-repo";

/// `OPENAI_BASE_URL` in a machine with a machine token.
pub const OPENAI_BASE_URL: &str = "http://127.0.0.1:7446/v1/inference";

/// `ANTHROPIC_BASE_URL` (Anthropic SDKs add `/v1/messages`).
pub const ANTHROPIC_BASE_URL: &str = "http://127.0.0.1:7446/v1/inference/anthropic";

/// The gateway's paths, under `/v1/inference/`, that may be called from a
/// machine: model calls and listings, never anything else of `apid`'s.
pub fn gateway_path(method: &str, rest: &str) -> bool {
    let rest = rest.split('?').next().unwrap_or(rest);
    match method {
        "POST" => matches!(
            rest,
            "responses" | "chat/completions" | "messages" | "anthropic/v1/messages"
        ),
        "GET" => matches!(rest, "models" | "usage"),
        _ => false,
    }
}

/// The host agent asking for machine M's token, at each boot and whenever
/// the one it holds nears its expiry or `recheck_secs` passed:
/// `POST /v1/agent/machines/{id}/inference-token`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InferenceTokenRequest {
    pub boot: Uuid,
}

/// A machine token (§17.4), or why the machine has none.
#[derive(Clone, Serialize, Deserialize)]
pub struct MachineInference {
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub expires_at: Option<OffsetDateTime>,
    /// Why there's no token: the cluster or the project doesn't allow them,
    /// the machine acts as a service account, ...
    #[serde(default)]
    pub reason: Option<String>,
    /// Ask again after this long, for a project that turned them on.
    pub recheck_secs: u64,
}

impl std::fmt::Debug for MachineInference {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MachineInference")
            .field("token", &self.token.as_ref().map(|_| "…"))
            .field("expires_at", &self.expires_at)
            .field("reason", &self.reason)
            .field("recheck_secs", &self.recheck_secs)
            .finish()
    }
}

/// Where Cloud Hypervisor delivers a guest's connections to host port
/// `port`: `<vsock socket>_<port>` (hybrid vsock).
pub fn host_socket(vsock: &Path, port: u32) -> PathBuf {
    let mut s = vsock.as_os_str().to_owned();
    s.push(format!("_{port}"));
    PathBuf::from(s)
}

/// Git's credential request (`git credential fill`), for HTTPS remotes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitCredentialRequest {
    pub protocol: String,
    pub host: String,
    /// `owner/repo.git` (git sends it with `credential.useHttpPath`).
    #[serde(default)]
    pub path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitCredential {
    pub username: String,
    pub password: String,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
}

/// A `[[secret]]` of the workspace's `.dwfs.toml` (§19.5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeclaredSecret {
    pub name: String,
    #[serde(default)]
    pub env: Option<String>,
    /// Relative to the workspace root.
    #[serde(default)]
    pub path: Option<String>,
    /// Octal, `0600` by default.
    #[serde(default)]
    pub mode: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecretsRequest {
    /// Made by the host agent for each start of the machine: `every-use`
    /// approvals hold for one boot.
    pub boot: Uuid,
    pub declared: Vec<DeclaredSecret>,
    /// The `version` the host agent holds for this boot: if nothing changed
    /// `apid` answers `unchanged` without reading 1Password again.
    #[serde(default)]
    pub have: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MachineSecrets {
    pub version: String,
    /// `have` is current: keep the values held, the rest of this is empty.
    pub unchanged: bool,
    /// Not secret, added to every process's environment: the org's git
    /// identity (§19.2).
    pub env: BTreeMap<String, String>,
    pub secrets: Vec<SecretValue>,
    /// What the machine needs and doesn't get, and why.
    pub withheld: Vec<Withheld>,
    /// Ask again (with `have`) after this long: a revoked user, binding or
    /// connection drops the values then (§19.6).
    pub recheck_secs: u64,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct SecretValue {
    pub name: String,
    pub value: String,
    pub target: SecretTarget,
}

impl std::fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretValue")
            .field("name", &self.name)
            .field("target", &self.target)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SecretTarget {
    /// In the environment of processes started on the machine.
    Env { var: String },
    /// A file in the workspace's local layer, never snapshotted (§13.5).
    File { path: String, mode: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Withheld {
    pub name: String,
    pub reason: WithheldReason,
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WithheldReason {
    /// "this project needs `NAME`": nothing is bound to it.
    Unbound,
    /// Waiting for a project editor's approval.
    Approval,
    Denied,
    /// 1Password couldn't be read, or the connection is broken.
    Unavailable,
}

/// An agent saving a secret it made, piped to `anastro-secret save` (§19.7).
#[derive(Clone, Serialize, Deserialize)]
pub struct SaveSecret {
    pub name: String,
    pub value: String,
    /// `api-credential`, `password`, `secure-note` or `document`.
    pub kind: String,
    #[serde(default)]
    pub host: Option<String>,
    /// Bind the name in the project to the new item.
    #[serde(default)]
    pub bind: bool,
    /// Replace the item an earlier save created for the project.
    #[serde(default)]
    pub replace: bool,
    /// The command line that produced it, for the approval card.
    #[serde(default)]
    pub command: Option<String>,
}

impl std::fmt::Debug for SaveSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SaveSecret")
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("host", &self.host)
            .field("bind", &self.bind)
            .field("replace", &self.replace)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretSaved {
    pub id: Uuid,
    pub name: String,
    /// Where it goes: `op://<vault>/<title>/<field>`.
    pub reference: String,
    pub pending_approval: bool,
    /// What the agent is shown: `saved NAME → op://… (pending approval)`.
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostRequest {
    /// `git credential fill`.
    GitCredential(GitCredentialRequest),
    /// `git credential reject`: the credential failed; mint a new one next time.
    GitReject(GitCredentialRequest),
    SaveSecret(SaveSecret),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "body", rename_all = "snake_case")]
pub enum HostReply {
    GitCredential(GitCredential),
    Saved(SecretSaved),
    Done,
    Error { message: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_sockets_and_values_stay_out_of_logs() {
        assert_eq!(
            host_socket(Path::new("/m/vsock.sock"), HOST_PORT),
            PathBuf::from("/m/vsock.sock_1025")
        );
        let v = SecretValue {
            name: "K".into(),
            value: "sk_live_x".into(),
            target: SecretTarget::Env { var: "K".into() },
        };
        assert!(!format!("{v:?}").contains("sk_live_x"));
        let t = MachineInference {
            token: Some("agw1.x.y".into()),
            expires_at: None,
            reason: None,
            recheck_secs: 60,
        };
        assert!(!format!("{t:?}").contains("agw1"));
        assert!(gateway_path("POST", "chat/completions"));
        assert!(gateway_path("POST", "anthropic/v1/messages"));
        assert!(gateway_path("GET", "usage?all=true"));
        assert!(!gateway_path("POST", "tokens"));
        assert!(!gateway_path("GET", "accounts"));
        assert!(!gateway_path("GET", "../projects"));
        assert!(!gateway_path("DELETE", "responses"));
        let json = serde_json::to_string(&HostReply::Error {
            message: "m".into(),
        })
        .unwrap();
        assert_eq!(json, r#"{"type":"error","body":{"message":"m"}}"#);
    }
}
