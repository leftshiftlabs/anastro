//! Orgs, projects, their members and service accounts (§18.8, §18.9).
//!
//! Commands act in one org: `--org`, else the context's `org`, else your
//! personal org. Projects are named within it.

use anastro_api_types::orgs::{AuditEvent, Member, Org, Project, ProjectInference, ServiceAccount};
use anastro_iroh_transport::Method;
use anyhow::{Context as _, bail};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::json;
use time::format_description::well_known::Rfc3339;

use crate::remote::Session;

#[derive(Subcommand)]
pub enum OrgCmd {
    /// The orgs you belong to, and your role in each.
    #[command(alias = "ls")]
    List,
    /// Create a shared org, which you own.
    Create { name: String },
    /// Rename the org.
    Rename { name: String },
    /// Delete the org, with its projects.
    Delete {
        /// Yes, delete it.
        #[arg(long)]
        yes: bool,
    },
    /// Leave the org.
    Leave,
    /// The org's members, and recovery links for them.
    #[command(alias = "members")]
    Member {
        #[command(subcommand)]
        cmd: Option<OrgMemberCmd>,
    },
    /// Invites to the org: make one, list them, withdraw one.
    #[command(alias = "invites")]
    Invite {
        #[command(subcommand)]
        cmd: InviteCmd,
    },
    /// Service accounts, which act with API keys (§18.4).
    #[command(name = "service-account", alias = "service-accounts")]
    ServiceAccount {
        #[command(subcommand)]
        cmd: ServiceAccountCmd,
    },
    /// The org's git identity and branch policy (§19.2); with flags, change them.
    Git(crate::integrations::GitArgs),
    /// The org's 1Password connections, and your personal ones (§19.4).
    #[command(name = "1password", alias = "op")]
    OnePassword {
        #[command(subcommand)]
        cmd: crate::integrations::OnePasswordCmd,
    },
    /// The org's audit log, newest first (§18.7).
    Audit(AuditArgs),
}

#[derive(Subcommand)]
pub enum OrgMemberCmd {
    #[command(flatten)]
    Member(MembersCmd<OrgRoleArg>),
    /// A recovery link for a user who lost every device (§18.3).
    Recover { user: String },
}

#[derive(Subcommand)]
pub enum InviteCmd {
    /// Invite someone by email: prints the link to send them.
    Create {
        email: String,
        /// Their org role: owner (if you are one), admin, member or viewer.
        #[arg(long)]
        role: Option<String>,
        /// A project of the org to add them to.
        #[arg(short = 'p', long)]
        project: Option<String>,
        /// Their role there: owner, editor or viewer.
        #[arg(long)]
        project_role: Option<String>,
    },
    /// The org's pending invites.
    #[command(alias = "ls")]
    List,
    /// Withdraw a pending invite, by its ID.
    #[command(alias = "rm")]
    Delete { id: String },
}

/// The project a command acts in.
#[derive(Args)]
pub struct ProjectScope {
    /// The project, by name or ID (default: the context's project).
    #[arg(short = 'p', long, global = true, env = "ANASTRO_PROJECT")]
    project: Option<String>,
}

impl ProjectScope {
    pub fn optional_name<'a>(&'a self, session: &'a Session) -> Option<&'a str> {
        self.project
            .as_deref()
            .or(session.context().project.as_deref())
    }

    pub fn name<'a>(&'a self, session: &'a Session) -> anyhow::Result<&'a str> {
        self.optional_name(session).context(
            "which project? Pass --project, set ANASTRO_PROJECT, or set the context's project",
        )
    }
}

#[derive(Subcommand)]
pub enum ProjectCmd {
    /// Read or set machine environment/capability defaults. Owners may set them.
    MachineDefaults {
        #[command(flatten)]
        project: ProjectScope,
        #[arg(long, conflicts_with_all = ["macos", "base"])]
        nix: Option<String>,
        #[arg(long, conflicts_with = "base", hide = true)]
        macos: bool,
        #[arg(long)]
        base: bool,
        #[arg(long = "capability", conflicts_with = "no_capabilities")]
        capabilities: Vec<String>,
        #[arg(long)]
        no_capabilities: bool,
    },
    /// Projects you can see in the org.
    #[command(alias = "ls")]
    List,
    /// Create a project, which you own.
    Create { name: String },
    /// Rename a project.
    Rename { project: String, name: String },
    /// Delete a project.
    Delete {
        project: String,
        /// Yes, delete it.
        #[arg(long)]
        yes: bool,
    },
    /// Make every token about a project issued so far stop working: its
    /// threads' and machines' (running ones get new ones) and gateway tokens
    /// made for it. Owners only.
    RevokeTokens { project: String },
    /// A project's settings; with flags, change them.
    ///
    /// Whether agents inside its machines may use the inference gateway with
    /// a machine token (§17.4), whether they may save secrets, and whether a
    /// save needs approval (§19.7).
    #[command(alias = "settings")]
    Set {
        #[command(flatten)]
        project: ProjectScope,
        /// Machine tokens for the inference gateway. Owners only; the
        /// cluster's `inference.policy.allow_machine_tokens` must allow them
        /// too.
        #[arg(long, action = clap::ArgAction::Set)]
        machine_tokens: Option<bool>,
        /// Whether agents may save secrets.
        #[arg(long, action = clap::ArgAction::Set)]
        allow_save: Option<bool>,
        /// Whether a save waits for someone's approval.
        #[arg(long, value_parser = ["always", "none"])]
        save_approval: Option<String>,
    },
    /// A project's members.
    #[command(alias = "members")]
    Member {
        #[command(flatten)]
        project: ProjectScope,
        #[command(subcommand)]
        cmd: Option<MembersCmd<ProjectRoleArg>>,
    },
    /// The GitHub repositories a project uses (§19.1).
    #[command(alias = "repos")]
    Repo {
        #[command(flatten)]
        project: ProjectScope,
        #[command(subcommand)]
        cmd: Option<crate::integrations::ReposCmd>,
    },
    /// The Linear teams a project's boards take issues from.
    LinearTeam {
        #[command(flatten)]
        project: ProjectScope,
        #[command(subcommand)]
        cmd: Option<crate::linear::LinearTeamCmd>,
    },
    /// A project's secrets from 1Password: bindings, approvals and agents'
    /// saves (§19.5–§19.7).
    #[command(alias = "secrets")]
    Secret {
        #[command(flatten)]
        project: ProjectScope,
        #[command(subcommand)]
        cmd: crate::integrations::SecretsCmd,
    },
    /// A project's shared notes (§15.3).
    ///
    /// Print them, add to them live, or let its agents read them.
    Notes {
        #[command(flatten)]
        project: ProjectScope,
        #[command(subcommand)]
        cmd: Option<crate::notes::NotesCmd>,
    },
    /// Turn the project's boards on or off (docs/boards.md §2), or say which
    /// they are. Owners turn them on; they're off by default.
    Boards {
        #[command(flatten)]
        project: ProjectScope,
        #[arg(value_enum)]
        to: Option<crate::notes::OnOff>,
    },
}

#[derive(Subcommand)]
pub enum MembersCmd<R: ValueEnum + Clone + Send + Sync + 'static> {
    /// List them (the default).
    #[command(alias = "ls")]
    List,
    /// Add a user, by name or ID.
    Add {
        user: String,
        #[arg(long, value_enum)]
        role: R,
    },
    /// Change a member's role.
    SetRole {
        user: String,
        #[arg(value_enum)]
        role: R,
    },
    /// Remove a member.
    #[command(alias = "rm")]
    Remove { user: String },
}

#[derive(Clone, Copy, ValueEnum)]
pub enum OrgRoleArg {
    Owner,
    Admin,
    Member,
    Viewer,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum ProjectRoleArg {
    Owner,
    Editor,
    Viewer,
}

trait Role {
    fn name(&self) -> &'static str;
}

impl Role for OrgRoleArg {
    fn name(&self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Admin => "admin",
            Self::Member => "member",
            Self::Viewer => "viewer",
        }
    }
}

impl Role for ProjectRoleArg {
    fn name(&self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Editor => "editor",
            Self::Viewer => "viewer",
        }
    }
}

#[derive(Args)]
pub struct AuditArgs {
    /// Only what this user did (`user:<id>`, or a user name).
    #[arg(long)]
    user: Option<String>,
    /// Only this project's records.
    #[arg(short = 'p', long)]
    project: Option<String>,
    /// An operation ID (`create_project`) or event type (`org.member.added`).
    #[arg(long)]
    action: Option<String>,
    /// Only what was done on this user's behalf, by their threads or through
    /// `/mcp` (`user:<id>`, a user ID, or a user name).
    #[arg(long)]
    acting_as: Option<String>,
    /// Only allowed or only denied requests.
    #[arg(long, value_parser = ["allow", "deny"])]
    decision: Option<String>,
    /// From this moment on (RFC 3339).
    #[arg(long)]
    since: Option<String>,
    /// Before this moment (RFC 3339).
    #[arg(long)]
    until: Option<String>,
    #[arg(long, default_value_t = 50)]
    limit: u16,
}

#[derive(Subcommand)]
pub enum ServiceAccountCmd {
    /// The org's service accounts, or a project's.
    #[command(alias = "ls")]
    List {
        #[arg(short = 'p', long)]
        project: Option<String>,
    },
    /// Create a service account in the org, or in one of its projects.
    Create {
        name: String,
        /// Belong to this project rather than the whole org.
        #[arg(short = 'p', long)]
        project: Option<String>,
        /// An org role (owner, admin, member, viewer), or with --project a
        /// project role (owner, editor, viewer).
        #[arg(long)]
        role: String,
    },
    /// Make every API key it was given so far stop working.
    RevokeKeys {
        name: String,
        #[arg(short = 'p', long)]
        project: Option<String>,
    },
    /// Delete it, and its keys with it.
    Delete {
        name: String,
        #[arg(short = 'p', long)]
        project: Option<String>,
    },
}

/// The org to act in, by name or ID.
pub(crate) async fn org(session: &Session, flag: Option<&str>) -> anyhow::Result<Org> {
    let wanted = flag.map(str::to_owned).or(session.context().org.clone());
    let orgs: Vec<Org> = session.call(None, Method::GET, "/v1/orgs", None).await?;
    match wanted {
        Some(w) => match orgs.iter().find(|o| o.name == w || o.id.to_string() == w) {
            Some(o) => Ok(o.clone()),
            // Cluster admins can name orgs they aren't in.
            None => session
                .call(None, Method::GET, &format!("/v1/orgs/{}", seg(&w)), None)
                .await
                .with_context(|| format!("org {w:?}")),
        },
        None => orgs
            .into_iter()
            .find(|o| o.personal)
            .context("you have no personal org; pass --org"),
    }
}

/// A project by ID, or by name in the org to act in.
pub(crate) async fn project_id(
    session: &Session,
    org_flag: Option<&str>,
    project: &str,
) -> anyhow::Result<uuid::Uuid> {
    if let Ok(id) = project.parse() {
        return Ok(id);
    }
    let o = org(session, org_flag).await?;
    Ok(self::project(session, &o, project).await?.id)
}

pub(crate) async fn project(session: &Session, org: &Org, name: &str) -> anyhow::Result<Project> {
    let projects: Vec<Project> = session
        .call(
            None,
            Method::GET,
            &format!("/v1/projects?org={}", org.id),
            None,
        )
        .await?;
    projects
        .into_iter()
        .find(|p| p.name == name || p.id.to_string() == name)
        .with_context(|| format!("no project {name:?} you can see in {}", org.name))
}

pub(crate) async fn service_account(
    session: &Session,
    org: &Org,
    project_name: Option<&str>,
    name: &str,
) -> anyhow::Result<ServiceAccount> {
    let path = match project_name {
        Some(p) => format!(
            "/v1/projects/{}/service-accounts",
            project(session, org, p).await?.id
        ),
        None => format!("/v1/orgs/{}/service-accounts", org.id),
    };
    let all: Vec<ServiceAccount> = session.call(None, Method::GET, &path, None).await?;
    all.into_iter()
        .find(|s| {
            (s.name == name || s.id.to_string() == name)
                && (project_name.is_some() || s.project_id.is_none())
        })
        .with_context(|| format!("no service account {name:?}"))
}

pub async fn org_cmd(session: &Session, flag: Option<&str>, cmd: OrgCmd) -> anyhow::Result<()> {
    match cmd {
        OrgCmd::List => {
            let orgs: Vec<Org> = session.call(None, Method::GET, "/v1/orgs", None).await?;
            let current = match flag.map(str::to_owned).or(session.context().org.clone()) {
                Some(c) => Some(c),
                None => orgs.iter().find(|o| o.personal).map(|o| o.name.clone()),
            };
            println!("{:<32} {:<8} {:<9} CREATED", "NAME", "ROLE", "KIND");
            for o in orgs {
                let mark = if current.as_deref() == Some(o.name.as_str()) {
                    " *"
                } else {
                    ""
                };
                println!(
                    "{:<32} {:<8} {:<9} {}",
                    format!("{}{mark}", o.name),
                    o.role.unwrap_or_default(),
                    if o.personal { "personal" } else { "shared" },
                    o.created_at.format(&Rfc3339)?
                );
            }
        }
        OrgCmd::Create { name } => {
            let org: Org = session
                .call(
                    None,
                    Method::POST,
                    "/v1/orgs",
                    Some(&json!({ "name": name })),
                )
                .await?;
            println!(
                "created org {}; use it with --org {} or `org = \"{}\"` in the client file's context",
                org.name, org.name, org.name
            );
        }
        OrgCmd::Rename { name } => {
            let org = org(session, flag).await?;
            let renamed: Org = session
                .call(
                    None,
                    Method::PATCH,
                    &format!("/v1/orgs/{}", org.id),
                    Some(&json!({ "name": name })),
                )
                .await?;
            println!("renamed {} to {}", org.name, renamed.name);
        }
        OrgCmd::Delete { yes } => {
            let org = org(session, flag).await?;
            if !yes {
                bail!(
                    "this deletes {} and its projects; pass --yes to delete it",
                    org.name
                );
            }
            let _: () = session
                .call(None, Method::DELETE, &format!("/v1/orgs/{}", org.id), None)
                .await?;
            println!("deleted {}", org.name);
        }
        OrgCmd::Member {
            cmd: Some(OrgMemberCmd::Recover { user }),
        } => crate::auth::recover(session, &user).await?,
        OrgCmd::Member { cmd } => {
            let org = org(session, flag).await?;
            let base = format!("/v1/orgs/{}/members", org.id);
            let cmd = cmd.map(|c| match c {
                OrgMemberCmd::Member(c) => c,
                OrgMemberCmd::Recover { .. } => unreachable!(),
            });
            members(session, &base, cmd).await?;
        }
        OrgCmd::Invite { cmd } => match cmd {
            InviteCmd::Create {
                email,
                role,
                project,
                project_role,
            } => {
                crate::auth::invite(
                    session,
                    flag,
                    &email,
                    role.as_deref(),
                    project.as_deref(),
                    project_role.as_deref(),
                )
                .await?
            }
            InviteCmd::List => crate::auth::list_invites(session, flag).await?,
            InviteCmd::Delete { id } => crate::auth::revoke_invite(session, flag, &id).await?,
        },
        OrgCmd::ServiceAccount { cmd } => service_account_cmd(session, flag, cmd).await?,
        OrgCmd::Git(args) => crate::integrations::git(session, flag, args).await?,
        OrgCmd::OnePassword { cmd } => {
            crate::integrations::one_password(session, flag, cmd).await?
        }
        OrgCmd::Leave => {
            let org = org(session, flag).await?;
            let _: () = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/orgs/{}/leave", org.id),
                    None,
                )
                .await?;
            println!("left {}", org.name);
        }
        OrgCmd::Audit(args) => {
            let org = org(session, flag).await?;
            audit(session, AuditScope::Org(&org), args).await?;
        }
    }
    Ok(())
}

/// Whose audit log to read.
pub(crate) enum AuditScope<'a> {
    Org(&'a Org),
    /// The whole cluster's; projects named by name are in this org.
    Cluster {
        org: Option<&'a str>,
    },
}

/// A user as `user:<id>`, a bare ID, or a name: a member's in an org, any
/// user's in the cluster.
async fn audit_user_id(
    session: &Session,
    scope: &AuditScope<'_>,
    u: String,
) -> anyhow::Result<String> {
    if let Some(id) = u.strip_prefix("user:") {
        return Ok(id.to_owned());
    }
    if uuid::Uuid::parse_str(&u).is_ok() {
        return Ok(u);
    }
    match scope {
        AuditScope::Org(org) => {
            let found: Vec<Member> = session
                .call(
                    None,
                    Method::GET,
                    &format!("/v1/orgs/{}/members", org.id),
                    None,
                )
                .await?;
            let m = found
                .into_iter()
                .find(|m| m.name == u)
                .with_context(|| format!("no member {u:?} in {}", org.name))?;
            Ok(m.user_id.to_string())
        }
        AuditScope::Cluster { .. } => Ok(crate::users::find(session, &u).await?.id.to_string()),
    }
}

/// The audit log, newest first (§18.7): an org's, or the cluster's.
pub(crate) async fn audit(
    session: &Session,
    scope: AuditScope<'_>,
    args: AuditArgs,
) -> anyhow::Result<()> {
    let mut query = vec![format!("limit={}", args.limit)];
    if let Some(u) = args.user {
        let actor = if u.contains(':') {
            u
        } else {
            format!("user:{}", audit_user_id(session, &scope, u).await?)
        };
        query.push(format!("actor={}", seg(&actor)));
    }
    if let Some(u) = args.acting_as {
        query.push(format!(
            "acting_as={}",
            audit_user_id(session, &scope, u).await?
        ));
    }
    if let Some(d) = args.decision {
        query.push(format!("decision={d}"));
    }
    if let Some(s) = args.until {
        time::OffsetDateTime::parse(&s, &Rfc3339)
            .with_context(|| format!("--until {s:?} isn't RFC 3339"))?;
        query.push(format!("until={}", seg(&s)));
    }
    if let Some(p) = args.project {
        let id = match &scope {
            AuditScope::Org(org) => project(session, org, &p).await?.id,
            AuditScope::Cluster { org } => project_id(session, *org, &p).await?,
        };
        query.push(format!("project={id}"));
    }
    if let Some(a) = args.action {
        query.push(format!("action={}", seg(&a)));
    }
    if let Some(s) = args.since {
        time::OffsetDateTime::parse(&s, &Rfc3339)
            .with_context(|| format!("--since {s:?} isn't RFC 3339"))?;
        query.push(format!("since={}", seg(&s)));
    }
    let path = match &scope {
        AuditScope::Org(org) => format!("/v1/orgs/{}/audit", org.id),
        AuditScope::Cluster { .. } => "/v1/cluster/audit".to_owned(),
    };
    let events: Vec<AuditEvent> = session
        .call(
            None,
            Method::GET,
            &format!("{path}?{}", query.join("&")),
            None,
        )
        .await?;
    for e in events {
        let what = e.payload["action"]
            .as_str()
            .map(|a| {
                format!(
                    "{a} {} {}",
                    e.payload["decision"].as_str().unwrap_or(""),
                    e.payload["resource"].as_str().unwrap_or("")
                )
            })
            .unwrap_or_else(|| e.type_.clone());
        let behalf = e.payload["acting_as"]
            .as_str()
            .map(|u| {
                let via = e.payload["via"].as_str().map(|v| format!(" via {v}"));
                format!(" for user:{u}{}", via.unwrap_or_default())
            })
            .unwrap_or_default();
        println!(
            "{} {:<52} {}{behalf}",
            e.created_at.format(&Rfc3339)?,
            e.subject,
            what.trim_end()
        );
    }
    Ok(())
}

pub async fn project_cmd(
    session: &Session,
    flag: Option<&str>,
    cmd: ProjectCmd,
) -> anyhow::Result<()> {
    match cmd {
        ProjectCmd::Repo { project, cmd } => {
            return crate::integrations::repos(session, flag, project.name(session)?, cmd).await;
        }
        ProjectCmd::Notes { project, cmd } => {
            return crate::notes::notes(session, flag, project.name(session)?, cmd).await;
        }
        ProjectCmd::LinearTeam { project, cmd } => {
            return crate::linear::teams(session, flag, project.name(session)?, cmd).await;
        }
        ProjectCmd::Secret { project, cmd } => {
            return crate::integrations::secrets(session, flag, project.name(session)?, cmd).await;
        }
        ProjectCmd::Boards { project, to } => {
            let id = project_id(session, flag, project.name(session)?).await?;
            let path = format!("/v1/projects/{id}");
            let p: Project = match to {
                None => session.call(None, Method::GET, &path, None).await?,
                Some(to) => {
                    let on = matches!(to, crate::notes::OnOff::On);
                    session
                        .call(
                            None,
                            Method::PATCH,
                            &format!("{path}/settings"),
                            Some(&serde_json::json!({ "boards": on })),
                        )
                        .await?
                }
            };
            println!(
                "boards are {} for {}",
                if p.boards { "on" } else { "off" },
                p.display_name
            );
            return Ok(());
        }
        _ => {}
    }
    let org = org(session, flag).await?;
    match cmd {
        ProjectCmd::Repo { .. }
        | ProjectCmd::LinearTeam { .. }
        | ProjectCmd::Notes { .. }
        | ProjectCmd::Secret { .. }
        | ProjectCmd::Boards { .. } => {
            unreachable!()
        }
        ProjectCmd::MachineDefaults {
            project: p,
            nix,
            macos,
            base,
            capabilities,
            no_capabilities,
        } => {
            let p = project(session, &org, p.name(session)?).await?;
            let path = format!("/v1/projects/{}/machine-defaults", p.id);
            let mut defaults: anastro_api_types::machines::MachineDefaults =
                session.call(None, Method::GET, &path, None).await?;
            let changed =
                nix.is_some() || macos || base || !capabilities.is_empty() || no_capabilities;
            if let Some(flake) = nix {
                defaults.environment =
                    Some(anastro_api_types::machines::Environment::Nix { flake });
            }
            if macos {
                defaults.environment = Some(anastro_api_types::machines::Environment::Macos);
            }
            if base {
                defaults.environment = Some(anastro_api_types::machines::Environment::Base);
            }
            if no_capabilities || !capabilities.is_empty() {
                defaults.capabilities = Some(capabilities);
            }
            if changed {
                defaults = session
                    .call(
                        None,
                        Method::PUT,
                        &path,
                        Some(&serde_json::to_value(&defaults)?),
                    )
                    .await?;
            }
            println!("{}", serde_json::to_string_pretty(&defaults)?);
        }
        ProjectCmd::List => {
            let projects: Vec<Project> = session
                .call(
                    None,
                    Method::GET,
                    &format!("/v1/projects?org={}", org.id),
                    None,
                )
                .await?;
            println!("{:<32} {:<38} CREATED", "NAME", "ID");
            for p in projects.into_iter().filter(|p| p.one_off_for.is_none()) {
                println!(
                    "{:<32} {:<38} {}",
                    p.name,
                    p.id,
                    p.created_at.format(&Rfc3339)?
                );
            }
        }
        ProjectCmd::Create { name } => {
            let p: Project = session
                .call(
                    None,
                    Method::POST,
                    "/v1/projects",
                    Some(&json!({ "org": org.id, "name": name })),
                )
                .await?;
            println!("created project {} in {} ({})", p.name, org.name, p.id);
        }
        ProjectCmd::Rename { project: p, name } => {
            let p = project(session, &org, &p).await?;
            let renamed: Project = session
                .call(
                    None,
                    Method::PATCH,
                    &format!("/v1/projects/{}", p.id),
                    Some(&json!({ "name": name })),
                )
                .await?;
            println!("renamed {} to {}", p.name, renamed.name);
        }
        ProjectCmd::Delete { project: p, yes } => {
            let p = project(session, &org, &p).await?;
            if !yes {
                bail!("this deletes project {}; pass --yes to delete it", p.name);
            }
            let _: () = session
                .call(
                    None,
                    Method::DELETE,
                    &format!("/v1/projects/{}", p.id),
                    None,
                )
                .await?;
            println!("deleted {}", p.name);
        }
        ProjectCmd::RevokeTokens { project: p } => {
            let p = project(session, &org, &p).await?;
            let _: () = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/projects/{}/revoke-tokens", p.id),
                    None,
                )
                .await?;
            println!("revoked the tokens issued so far for {}", p.name);
        }
        ProjectCmd::Member { project: p, cmd } => {
            let p = project(session, &org, p.name(session)?).await?;
            members(session, &format!("/v1/projects/{}/members", p.id), cmd).await?;
        }
        ProjectCmd::Set {
            project: p,
            machine_tokens,
            allow_save,
            save_approval,
        } => {
            let p = project(session, &org, p.name(session)?).await?;
            let path = format!("/v1/projects/{}/inference", p.id);
            let got: ProjectInference = match machine_tokens {
                Some(on) => {
                    session
                        .call(
                            None,
                            Method::PATCH,
                            &path,
                            Some(&json!({ "machine_tokens": on })),
                        )
                        .await?
                }
                None => session.call(None, Method::GET, &path, None).await?,
            };
            let on = if got.machine_tokens { "on" } else { "off" };
            println!("machine tokens for {}: {on}", p.name);
            if got.machine_tokens && !got.cluster_allows {
                println!(
                    "the cluster doesn't allow them (inference.policy.allow_machine_tokens), so its machines get none"
                );
            }
            crate::integrations::secret_settings(session, &p, allow_save, save_approval).await?;
        }
    }
    Ok(())
}

async fn members<R: ValueEnum + Clone + Send + Sync + Role + 'static>(
    session: &Session,
    base: &str,
    cmd: Option<MembersCmd<R>>,
) -> anyhow::Result<()> {
    let list: Vec<Member> = match cmd.unwrap_or(MembersCmd::List) {
        MembersCmd::List => session.call(None, Method::GET, base, None).await?,
        MembersCmd::Add { user, role } | MembersCmd::SetRole { user, role } => {
            session
                .call(
                    None,
                    Method::PUT,
                    &format!("{base}/{}", seg(&user)),
                    Some(&json!({ "role": role.name() })),
                )
                .await?
        }
        MembersCmd::Remove { user } => {
            let _: () = session
                .call(
                    None,
                    Method::DELETE,
                    &format!("{base}/{}", seg(&user)),
                    None,
                )
                .await?;
            session.call(None, Method::GET, base, None).await?
        }
    };
    println!("{:<32} {:<8} SINCE", "NAME", "ROLE");
    for m in list {
        println!(
            "{:<32} {:<8} {}",
            m.name,
            m.role,
            m.created_at.format(&Rfc3339)?
        );
    }
    Ok(())
}

async fn service_account_cmd(
    session: &Session,
    flag: Option<&str>,
    cmd: ServiceAccountCmd,
) -> anyhow::Result<()> {
    let org = org(session, flag).await?;
    match cmd {
        ServiceAccountCmd::List { project: p } => {
            let path = match p {
                Some(p) => format!(
                    "/v1/projects/{}/service-accounts",
                    project(session, &org, &p).await?.id
                ),
                None => format!("/v1/orgs/{}/service-accounts", org.id),
            };
            let all: Vec<ServiceAccount> = session.call(None, Method::GET, &path, None).await?;
            println!("{:<32} {:<8} {:<38} ID", "NAME", "ROLE", "PROJECT");
            for s in all {
                println!(
                    "{:<32} {:<8} {:<38} {}",
                    s.name,
                    s.role,
                    s.project_id.map(|p| p.to_string()).unwrap_or_default(),
                    s.id
                );
            }
        }
        ServiceAccountCmd::Create {
            name,
            project: p,
            role,
        } => {
            let path = match &p {
                Some(p) => format!(
                    "/v1/projects/{}/service-accounts",
                    project(session, &org, p).await?.id
                ),
                None => format!("/v1/orgs/{}/service-accounts", org.id),
            };
            let s: ServiceAccount = session
                .call(
                    None,
                    Method::POST,
                    &path,
                    Some(&json!({ "name": name, "role": role })),
                )
                .await?;
            println!(
                "created service account {} ({}); give it a key with `anastroctl account key create --service-account {}{} --ttl 30d`",
                s.name,
                s.id,
                s.name,
                p.map(|p| format!(" --sa-project {p}")).unwrap_or_default()
            );
        }
        ServiceAccountCmd::RevokeKeys { name, project: p } => {
            let s = service_account(session, &org, p.as_deref(), &name).await?;
            let _: () = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/service-accounts/{}/revoke-keys", s.id),
                    None,
                )
                .await?;
            println!("revoked every API key of {}", s.name);
        }
        ServiceAccountCmd::Delete { name, project: p } => {
            let s = service_account(session, &org, p.as_deref(), &name).await?;
            let _: () = session
                .call(
                    None,
                    Method::DELETE,
                    &format!("/v1/service-accounts/{}", s.id),
                    None,
                )
                .await?;
            println!("deleted {}", s.name);
        }
    }
    Ok(())
}

/// Percent-encode a path segment or query value.
pub(crate) fn seg(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out += &format!("%{b:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn project_scope_uses_the_context_unless_explicit() {
        let path =
            std::env::temp_dir().join(format!("anastroctl-project-{}.toml", uuid::Uuid::now_v7()));
        std::fs::write(
            &path,
            "current = 'test'\n[contexts.test]\nproject = 'api'\n",
        )
        .unwrap();
        let session = Session::open(
            &path,
            None,
            crate::remote::As::Operator(Box::new(anastro_iroh_transport::SecretKey::generate())),
        )
        .await
        .unwrap();
        assert_eq!(
            ProjectScope { project: None }.name(&session).unwrap(),
            "api"
        );
        assert_eq!(
            ProjectScope {
                project: Some("other".into())
            }
            .name(&session)
            .unwrap(),
            "other"
        );
        session.close().await;
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn segments() {
        assert_eq!(seg("Alice Smith"), "Alice%20Smith");
        assert_eq!(seg("user:1"), "user%3A1");
    }
}
