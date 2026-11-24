//! The cluster's users, for cluster admins (§18.1, §18.9).

use anastro_api_types::orgs::User;
use anastro_iroh_transport::Method;
use anyhow::Context as _;
use clap::{Subcommand, ValueEnum};
use serde_json::json;
use time::format_description::well_known::Rfc3339;

use crate::orgs::seg;
use crate::remote::Session;

#[derive(Subcommand)]
pub enum UsersCmd {
    /// Every user in the cluster, with their cluster role.
    #[command(alias = "ls")]
    List {
        /// Only disabled users.
        #[arg(long)]
        disabled: bool,
    },
    /// Disable a user, by name or ID.
    ///
    /// They keep their history, but none of their devices or API keys
    /// authenticates, and their threads are paused.
    Disable { user: String },
    /// Enable a disabled user again.
    Enable { user: String },
    /// Set a user's cluster role, or take it away with `none`.
    SetRole {
        user: String,
        #[arg(value_enum)]
        role: ClusterRoleArg,
    },
}

#[derive(Clone, Copy, ValueEnum)]
pub enum ClusterRoleArg {
    #[value(name = "cluster:admin", alias = "admin")]
    Admin,
    #[value(name = "cluster:operator", alias = "operator")]
    Operator,
    #[value(name = "cluster:viewer", alias = "viewer")]
    Viewer,
    None,
}

impl ClusterRoleArg {
    fn name(self) -> Option<&'static str> {
        match self {
            Self::Admin => Some("cluster:admin"),
            Self::Operator => Some("cluster:operator"),
            Self::Viewer => Some("cluster:viewer"),
            Self::None => None,
        }
    }
}

/// A user by name or ID.
pub(crate) async fn find(session: &Session, user: &str) -> anyhow::Result<User> {
    let all: Vec<User> = session
        .call(None, Method::GET, "/v1/cluster/users", None)
        .await?;
    all.into_iter()
        .find(|u| u.name == user || u.id.to_string() == user)
        .with_context(|| format!("no user {user:?}"))
}

pub async fn run(session: &Session, cmd: UsersCmd) -> anyhow::Result<()> {
    match cmd {
        UsersCmd::List { disabled } => {
            let path = if disabled {
                "/v1/cluster/users?disabled=true"
            } else {
                "/v1/cluster/users"
            };
            let users: Vec<User> = session.call(None, Method::GET, path, None).await?;
            println!(
                "{:<32} {:<16} {:<8} {:<32} CREATED",
                "NAME", "CLUSTER ROLE", "STATUS", "EMAIL"
            );
            for u in users {
                println!(
                    "{:<32} {:<16} {:<8} {:<32} {}",
                    u.name,
                    u.cluster_role.unwrap_or_default(),
                    if u.disabled_at.is_some() {
                        "disabled"
                    } else {
                        "enabled"
                    },
                    u.email.unwrap_or_default(),
                    u.created_at.format(&Rfc3339)?
                );
            }
        }
        UsersCmd::Disable { user } => {
            let u: User = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/cluster/users/{}/disable", seg(&user)),
                    None,
                )
                .await?;
            println!(
                "disabled {}: their devices and API keys no longer authenticate, and their threads are paused",
                u.name
            );
        }
        UsersCmd::Enable { user } => {
            let u: User = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/cluster/users/{}/enable", seg(&user)),
                    None,
                )
                .await?;
            println!("enabled {}", u.name);
        }
        UsersCmd::SetRole { user, role } => {
            let u: User = session
                .call(
                    None,
                    Method::PUT,
                    &format!("/v1/cluster/users/{}/cluster-role", seg(&user)),
                    Some(&json!({ "cluster_role": role.name() })),
                )
                .await?;
            match u.cluster_role {
                Some(r) => println!("{} is {r}", u.name),
                None => println!("{} has no cluster role", u.name),
            }
        }
    }
    Ok(())
}
