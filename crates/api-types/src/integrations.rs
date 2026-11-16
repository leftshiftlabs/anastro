//! Org integrations (§19): the GitHub App, installations and project
//! repositories, git settings, 1Password connections, secret bindings,
//! approvals and agents' saves. Nothing here ever carries a secret value.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::ToSchema;
use uuid::Uuid;

/// The cluster's GitHub App (§19.1).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct GithubApp {
    pub app_id: i64,
    pub slug: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    pub html_url: String,
    /// `<slug>[bot]`, the default committer.
    pub bot: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_email: Option<String>,
    /// Users can link their GitHub accounts (the app has a client secret).
    pub user_authorization: bool,
    /// GitHub sends webhooks (the app has a webhook secret).
    pub webhooks: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// `POST /v1/integrations/github/app/manifest`: start the manifest flow.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AppManifestRequest {
    /// Where GitHub sends the browser back with `code` and `state` (the UI,
    /// or `anastroctl`'s loopback listener).
    pub redirect_url: String,
    /// Register the app under this GitHub organization; default: the
    /// signed-in GitHub user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_org: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Ask for administration: write, so Anastro can set up branch rulesets.
    #[serde(default)]
    pub administration: bool,
    /// Let any GitHub account install it, not only its owner: a user's app
    /// can then reach their organizations' repositories too. Installing it
    /// still links nothing to an org without the install's state.
    #[serde(default)]
    pub public: bool,
    /// The UI's origin, when the UI starts the flow: GitHub sends installs
    /// and users' account links back to its GitHub settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_url: Option<String>,
}

/// Post `manifest` (as the form field `manifest`) to `post_url` from a browser.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AppManifest {
    pub post_url: String,
    pub manifest: serde_json::Value,
    pub state: String,
}

/// GitHub's one-time code from the manifest flow's redirect.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AppConversion {
    pub code: String,
    pub state: String,
}

/// An app registered by hand.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ImportApp {
    pub app_id: i64,
    /// PEM.
    pub private_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_secret: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct GithubInstallation {
    pub id: i64,
    pub account: String,
    /// `Organization` or `User`.
    pub account_type: String,
    /// `all` or `selected`.
    pub repository_selection: String,
    /// The Anastro org it belongs to; none until an org admin links it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org: Option<Uuid>,
    pub suspended: bool,
    pub removed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct InstallUrl {
    /// Install the app here; GitHub returns to the app's setup URL with the
    /// installation and `state`.
    pub url: String,
    pub state: String,
}

/// Link an installation to an org: with the `state` its install started
/// with, or as a cluster admin.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LinkInstallation {
    pub installation_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
}

/// Finish an install without GitHub's redirect: the `state` it started with.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ClaimInstallations {
    pub state: String,
}

/// What a claim linked: installations made since the install began that the
/// caller's GitHub account can reach. Empty while GitHub has none yet.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ClaimedInstallations {
    pub linked: Vec<GithubInstallation>,
}

/// A repository a project uses (§19.1).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ProjectRepo {
    /// `owner/name`.
    pub repo: String,
    pub installation_id: i64,
    /// Read-write; otherwise tokens are read-only.
    pub write: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub added_at: OffsetDateTime,
}

/// A repository one of the org's installations covers, which a project can
/// add.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AvailableRepo {
    /// `owner/name`.
    pub repo: String,
    pub installation_id: i64,
    pub private: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AddRepo {
    /// `owner/name`.
    pub repo: String,
    #[serde(default)]
    pub write: bool,
}

/// A user's linked GitHub account.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct GithubUserLink {
    pub login: String,
    pub github_id: i64,
    /// The address commits use (§19.2): the one chosen, else the no-reply
    /// address.
    pub email: String,
    /// The account's no-reply address.
    pub noreply_email: String,
    /// The name commits use (§19.2): the one chosen, else `profile_name`.
    pub name: String,
    /// The GitHub profile's name, else the login.
    pub profile_name: String,
    #[serde(with = "time::serde::rfc3339")]
    pub linked_at: OffsetDateTime,
}

/// An address a linked account's commits can use.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct GithubCommitEmail {
    pub email: String,
    /// The account's no-reply address.
    pub noreply: bool,
    /// The account's primary email on GitHub.
    pub primary: bool,
}

/// Change a linked account. A field left out stays as it is.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct UpdateGithubUser {
    /// The address commits use: one of the account's verified GitHub emails.
    /// Null, or the no-reply address, means the no-reply address.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schema(value_type = Option<String>)]
    pub commit_email: Option<Option<String>>,
    /// The name commits use. Null or blank means the GitHub profile's name.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schema(value_type = Option<String>)]
    pub commit_name: Option<Option<String>>,
}

/// A field that's there, even as `null`: `Some`. Left out, `default` makes it `None`.
fn present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<String>>, D::Error> {
    Ok(Some(Option::deserialize(d)?))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct AuthorizeRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect_uri: Option<String>,
    /// What started the flow. With the tunnel on (§11.5), the provider
    /// redirects to the hooks hostname instead of `redirect_uri`, which sends
    /// this kind of client back, and the response carries a `claim` secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<ClientKind>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AuthorizeUrl {
    pub url: String,
    pub state: String,
    /// The redirect store's claim secret (`POST /v1/redirects/claim`), when
    /// the provider redirects to the hooks hostname.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim: Option<String>,
}

/// The client a flow sends back to once its provider redirects (§11.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum ClientKind {
    /// `anastroctl`, which polls the claim: the page says to return to it.
    Cli,
    /// The desktop app, which the page sends back to through `anastro://`.
    Desktop,
    /// The iPhone app, likewise.
    Ios,
}

impl ClientKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cli => "cli",
            Self::Desktop => "desktop",
            Self::Ios => "ios",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ClaimRedirect {
    pub state: String,
    pub claim: String,
    /// The code the landing gave the browser that came back: in the apps'
    /// `anastro://redirects/done` link, or shown to type into anastroctl.
    /// Without it, a landed redirect answers 428; a wrong one spends it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verifier: Option<String>,
}

/// A provider's redirect, as it landed on the hooks hostname.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct ClaimedRedirect {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_description: Option<String>,
    /// Every parameter the redirect carried but `state`, such as a
    /// connector's `iss`, `mcp_server` and `mcp_issuer`.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub params: std::collections::BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LinkUser {
    pub code: String,
    pub state: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GitAuthor {
    /// The machine's acting-as user, by their linked GitHub account.
    #[default]
    User,
    Bot,
    Fixed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GitCommitter {
    #[default]
    Bot,
    Author,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CommitSigning {
    /// UI and `git.commit` commits go through GitHub's API, verified.
    #[default]
    Verified,
    Unsigned,
}

/// An org's git identity and branch policy (§19.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GitSettings {
    pub author: GitAuthor,
    /// With `author = fixed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_email: Option<String>,
    pub committer: GitCommitter,
    /// Templates appended to commit messages: `{user.name}`,
    /// `{user.github_email}`, `{thread.id}`, `{machine.name}`.
    pub trailers: Vec<String>,
    pub branch_prefix: String,
    pub signing: CommitSigning,
}

impl Default for GitSettings {
    fn default() -> Self {
        Self {
            author: GitAuthor::User,
            author_name: None,
            author_email: None,
            committer: GitCommitter::Bot,
            trailers: Vec::new(),
            branch_prefix: "anastro/".into(),
            signing: CommitSigning::Verified,
        }
    }
}

/// `anastroctl org 1password connect`: the token comes in once and is
/// never shown again.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ConnectOnePassword {
    pub token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Only for the caller's own threads and machines.
    #[serde(default)]
    pub personal: bool,
    /// The vaults the org may use, by name or ID; default: every vault the
    /// token sees.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vaults: Option<Vec<String>>,
    /// The vault agents save to (§19.7); it must be enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_vault: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OpVault {
    pub id: String,
    pub name: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionStatus {
    Active,
    /// The token was refused (deleted or expired): reconnect it.
    Broken,
}

/// A 1Password connection (§19.4), without its token.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OpConnection {
    pub id: Uuid,
    pub org: Uuid,
    pub label: String,
    /// The user a personal connection belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<Uuid>,
    pub vaults: Vec<OpVault>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_vault: Option<String>,
    pub status: ConnectionStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_detail: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct UpdateConnection {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The enabled vaults, by name or ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vaults: Option<Vec<String>>,
    /// Name or ID; empty to have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_vault: Option<String>,
}

/// An item, by name; the binding picker never shows values (§19.5).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OpItem {
    pub id: String,
    pub title: String,
    pub category: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OpItemFields {
    pub id: String,
    pub title: String,
    pub category: String,
    pub fields: Vec<OpField>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OpField {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    /// `op://…` for this field.
    pub reference: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "kebab-case")]
#[schema(as = BindingApproval)]
pub enum Approval {
    #[default]
    None,
    /// A project editor approves the first time each machine needs it.
    FirstUse,
    /// ... and every time a machine starts or resumes with it.
    EveryUse,
}

impl Approval {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::FirstUse => "first-use",
            Self::EveryUse => "every-use",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "none" => Some(Self::None),
            "first-use" => Some(Self::FirstUse),
            "every-use" => Some(Self::EveryUse),
            _ => None,
        }
    }
}

/// Where a declared secret comes from (§19.5).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SecretBinding {
    pub name: String,
    pub reference: String,
    pub connection: Uuid,
    pub approval: Approval,
    /// Bound to an item Anastro created when an agent saved it.
    pub created_item: bool,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub last_resolved_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct BindSecret {
    /// `op://vault/item[/section]/field`.
    pub reference: String,
    /// Which connection resolves it; default: the org's only one that has
    /// the vault enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<Uuid>,
    #[serde(default)]
    pub approval: Approval,
}

/// A name a machine declared that the project hasn't bound.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SecretNeed {
    pub name: String,
    #[serde(with = "time::serde::rfc3339")]
    pub last_seen: OffsetDateTime,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SaveApproval {
    #[default]
    Always,
    None,
}

/// `[secrets]` of a project (§19.7).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SecretSettings {
    /// Agents may save secrets.
    pub allow_save: bool,
    pub save_approval: SaveApproval,
}

impl Default for SecretSettings {
    fn default() -> Self {
        Self {
            allow_save: true,
            save_approval: SaveApproval::Always,
        }
    }
}

/// `anastroctl project secret list`: names, sources, last resolved; never values.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ProjectSecrets {
    pub bindings: Vec<SecretBinding>,
    pub needed: Vec<SecretNeed>,
    pub settings: SecretSettings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalStatus {
    Pending,
    Approved,
    Denied,
}

/// A machine waiting for a binding's approval.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SecretApproval {
    pub id: Uuid,
    pub name: String,
    pub machine: Uuid,
    pub status: ApprovalStatus,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Decide {
    pub approve: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SaveStatus {
    PendingApproval,
    Queued,
    Saved,
    Failed,
    Rejected,
}

/// A secret an agent saved (§19.7). The approval card shows this, never the
/// value.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SecretSave {
    pub id: Uuid,
    pub name: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// The command that produced it, as the machine reported it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    pub connection: Uuid,
    pub vault: String,
    pub title: String,
    pub replace: bool,
    pub bind: bool,
    pub status: SaveStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<Uuid>,
    pub acting_as: Uuid,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub saved_at: Option<OffsetDateTime>,
}

/// Approve (optionally renamed, or to another enabled write vault) or reject.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DecideSave {
    pub approve: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// A vault of the same connection, by name or ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault: Option<String>,
}
