//! Orgs, projects, their members and service accounts (§18.8, §18.9).
//!
//! Commands act in one org: `--org`, else the context's `org`, else your
//! personal org. Projects are named within it.

use anastro_api_types::orgs::{
    AuditEvent, Member, Org, Project, ProjectInference, ServiceAccount, ServiceAccountToken,
};
use anastro_iroh_transport::Method;
use anyhow::{Context as _, bail};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::json;
use time::format_description::well_known::Rfc3339;

use crate::remote::Session;

#[derive(Subcommand)]
pub enum OrgCmd {
    /// The orgs you belong to, and your role in each.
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
    /// The org's members.
    Members {
        #[command(subcommand)]
        cmd: Option<MembersCmd<OrgRoleArg>>,
    },
    /// Leave the org.
    Leave,
    /// The org's audit log, newest first (§18.7).
    Audit(AuditArgs),
}

#[derive(Subcommand)]
pub enum ProjectCmd {
    /// Projects you can see in the org.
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
    /// A project's members.
    Members {
        project: String,
        #[command(subcommand)]
        cmd: Option<MembersCmd<ProjectRoleArg>>,
    },
    /// Whether agents inside the project's machines may use the inference
    /// gateway with a machine token (§17.4); set it with `--machine-tokens`.
    Inference {
        project: String,
        /// Owners only; the cluster's `inference.policy.allow_machine_tokens`
        /// must allow them too.
        #[arg(long, action = clap::ArgAction::Set)]
        machine_tokens: Option<bool>,
    },
    /// A project's shared notes (§15.3): show them, add to them live, or
    /// let its agents read them.
    Notes {
        project: String,
        #[command(subcommand)]
        cmd: Option<crate::notes::NotesCmd>,
    },
    /// The GitHub repositories a project uses (§19.1).
    Repos {
        project: String,
        #[command(subcommand)]
        cmd: Option<crate::integrations::ReposCmd>,
    },
}

#[derive(Subcommand)]
pub enum MembersCmd<R: ValueEnum + Clone + Send + Sync + 'static> {
    /// List them (the default).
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
    #[arg(long)]
    project: Option<String>,
    /// An operation ID (`create_project`) or event type (`org.member.added`).
    #[arg(long)]
    action: Option<String>,
    /// From this moment on (RFC 3339).
    #[arg(long)]
    since: Option<String>,
    #[arg(long, default_value_t = 50)]
    limit: u16,
}

#[derive(Subcommand)]
pub enum ServiceAccountCmd {
    /// The org's service accounts, or a project's.
    List {
        #[arg(long)]
        project: Option<String>,
    },
    /// Create a service account in the org, or in one of its projects.
    Create {
        name: String,
        /// Belong to this project rather than the whole org.
        #[arg(long)]
        project: Option<String>,
        /// An org role (owner, admin, member, viewer), or with --project a
        /// project role (owner, editor, viewer).
        #[arg(long)]
        role: String,
    },
    /// Print a short-lived token for it, for `Authorization: Bearer`.
    Token {
        name: String,
        #[arg(long)]
        project: Option<String>,
        /// How long it lasts: 90s, 30m, 1h, ... up to 24h.
        #[arg(long, default_value = "1h")]
        ttl: String,
    },
    /// Make every token it was issued so far stop working.
    RevokeTokens {
        name: String,
        #[arg(long)]
        project: Option<String>,
    },
    /// Delete it, and its tokens with it.
    Delete {
        name: String,
        #[arg(long)]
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
        OrgCmd::Members { cmd } => {
            let org = org(session, flag).await?;
            let base = format!("/v1/orgs/{}/members", org.id);
            members(session, &base, cmd).await?;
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
            let mut query = vec![format!("limit={}", args.limit)];
            if let Some(u) = args.user {
                let actor = if u.contains(':') {
                    u
                } else {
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
                    format!("user:{}", m.user_id)
                };
                query.push(format!("actor={}", seg(&actor)));
            }
            if let Some(p) = args.project {
                query.push(format!("project={}", project(session, &org, &p).await?.id));
            }
            if let Some(a) = args.action {
                query.push(format!("action={}", seg(&a)));
            }
            if let Some(s) = args.since {
                time::OffsetDateTime::parse(&s, &Rfc3339)
                    .with_context(|| format!("--since {s:?} isn't RFC 3339"))?;
                query.push(format!("since={}", seg(&s)));
            }
            let events: Vec<AuditEvent> = session
                .call(
                    None,
                    Method::GET,
                    &format!("/v1/orgs/{}/audit?{}", org.id, query.join("&")),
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
                println!(
                    "{} {:<52} {}",
                    e.created_at.format(&Rfc3339)?,
                    e.subject,
                    what.trim_end()
                );
            }
        }
    }
    Ok(())
}

pub async fn project_cmd(
    session: &Session,
    flag: Option<&str>,
    cmd: ProjectCmd,
) -> anyhow::Result<()> {
    if let ProjectCmd::Repos { project, cmd } = cmd {
        return crate::integrations::repos(session, flag, &project, cmd).await;
    }
    if let ProjectCmd::Notes { project, cmd } = cmd {
        return crate::notes::notes(session, flag, &project, cmd).await;
    }
    let org = org(session, flag).await?;
    match cmd {
        ProjectCmd::Repos { .. } | ProjectCmd::Notes { .. } => unreachable!(),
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
            for p in projects {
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
        ProjectCmd::Members { project: p, cmd } => {
            let p = project(session, &org, &p).await?;
            members(session, &format!("/v1/projects/{}/members", p.id), cmd).await?;
        }
        ProjectCmd::Inference {
            project: p,
            machine_tokens,
        } => {
            let p = project(session, &org, &p).await?;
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

pub async fn service_account_cmd(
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
                "created service account {} ({}); get it a token with `anastroctl service-accounts token {}{}`",
                s.name,
                s.id,
                s.name,
                p.map(|p| format!(" --project {p}")).unwrap_or_default()
            );
        }
        ServiceAccountCmd::Token {
            name,
            project: p,
            ttl,
        } => {
            let s = service_account(session, &org, p.as_deref(), &name).await?;
            let token: ServiceAccountToken = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/service-accounts/{}/tokens", s.id),
                    Some(&json!({ "ttl_seconds": parse_ttl(&ttl)? })),
                )
                .await?;
            eprintln!("expires {}", token.expires_at.format(&Rfc3339)?);
            println!("{}", token.token);
        }
        ServiceAccountCmd::RevokeTokens { name, project: p } => {
            let s = service_account(session, &org, p.as_deref(), &name).await?;
            let _: () = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/service-accounts/{}/revoke-tokens", s.id),
                    None,
                )
                .await?;
            println!("revoked every token of {}", s.name);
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

/// `90s`, `30m`, `1h`, or plain seconds.
fn parse_ttl(s: &str) -> anyhow::Result<u32> {
    let (n, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
    let n: u32 = n.parse().with_context(|| format!("bad ttl {s:?}"))?;
    let mult = match unit {
        "" | "s" => 1,
        "m" => 60,
        "h" => 3600,
        _ => bail!("bad ttl {s:?}: use s, m or h"),
    };
    n.checked_mul(mult)
        .with_context(|| format!("ttl {s:?} is too long"))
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

    #[test]
    fn ttls() {
        assert_eq!(parse_ttl("90").unwrap(), 90);
        assert_eq!(parse_ttl("30m").unwrap(), 1800);
        assert_eq!(parse_ttl("1h").unwrap(), 3600);
        assert!(parse_ttl("1d").is_err());
        assert!(parse_ttl("h").is_err());
    }

    #[test]
    fn segments() {
        assert_eq!(seg("Alice Smith"), "Alice%20Smith");
        assert_eq!(seg("user:1"), "user%3A1");
    }
}
