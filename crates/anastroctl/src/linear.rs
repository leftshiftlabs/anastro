//! `anastroctl apps linear`: the org's Linear workspaces, each connected through
//! a Linear app of its own; and `anastroctl project linear-team`: the teams
//! a project uses.

use anastro_api_types::linear::{LinearState, LinearTeam, LinearWebhook, LinearWorkspace};
use anastro_iroh_transport::Method;
use anyhow::{Context as _, bail};
use clap::Subcommand;
use serde_json::json;
use uuid::Uuid;

use crate::orgs::{org, project};
use crate::remote::Session;

#[derive(Subcommand)]
pub enum LinearCmd {
    /// Connect a workspace through a Linear OAuth app made for it, with
    /// client credentials turned on. Org admins.
    Connect {
        client_id: String,
        /// Its client secret; asked for without it.
        #[arg(long, env = "ANASTRO_LINEAR_CLIENT_SECRET", hide_env_values = true)]
        client_secret: Option<String>,
    },
    /// The org's workspaces, and how their changes reach the cluster.
    #[command(alias = "ls")]
    Status,
    /// A workspace's teams, to add to projects.
    Teams { workspace: String },
    /// A webhook added in Linear by hand: its signing secret (asked for).
    WebhookSecret { workspace: String },
    /// Disconnect a workspace; its cards and sources stay, and stop syncing.
    Disconnect { workspace: String },
}

#[derive(Subcommand)]
pub enum LinearTeamCmd {
    /// The project's Linear teams (the default).
    #[command(alias = "ls")]
    List,
    /// Add a team (its key or ID) of one of the org's workspaces. Project owners.
    Add {
        team: String,
        /// Its workspace, by name or ID; the only one by default.
        #[arg(long)]
        workspace: Option<String>,
    },
    #[command(alias = "remove")]
    Rm { team: String },
    /// A team's workflow states.
    States { team: String },
}

async fn workspaces(session: &Session, org: Uuid) -> anyhow::Result<Vec<LinearWorkspace>> {
    session
        .call(None, Method::GET, &format!("/v1/orgs/{org}/linear"), None)
        .await
}

async fn workspace(
    session: &Session,
    org: Uuid,
    key: Option<&str>,
) -> anyhow::Result<LinearWorkspace> {
    let list = workspaces(session, org).await?;
    match key {
        None if list.len() == 1 => Ok(list.into_iter().next().unwrap()),
        None if list.is_empty() => {
            bail!("the org has no Linear workspace: `anastroctl apps linear connect`")
        }
        None => bail!("which workspace? Pass --workspace"),
        Some(k) => list
            .into_iter()
            .find(|w| {
                w.id.to_string() == k
                    || w.name.eq_ignore_ascii_case(k)
                    || w.url_key.eq_ignore_ascii_case(k)
            })
            .with_context(|| format!("no Linear workspace {k:?} in the org")),
    }
}

fn secret(given: Option<String>, prompt: &str) -> anyhow::Result<String> {
    match given {
        Some(s) => Ok(s),
        None => Ok(rpassword::prompt_password(prompt)?),
    }
}

pub async fn run(session: &Session, flag: Option<&str>, cmd: LinearCmd) -> anyhow::Result<()> {
    let o = org(session, flag).await?;
    let base = format!("/v1/orgs/{}/linear", o.id);
    match cmd {
        LinearCmd::Connect {
            client_id,
            client_secret,
        } => {
            let client_secret = secret(client_secret, "Client secret: ")?;
            let w: LinearWorkspace = session
                .call(
                    None,
                    Method::POST,
                    &base,
                    Some(&json!({ "client_id": client_id, "client_secret": client_secret })),
                )
                .await?;
            print_workspace(&w);
        }
        LinearCmd::Status => {
            let list = workspaces(session, o.id).await?;
            if list.is_empty() {
                println!("no Linear workspaces: `anastroctl apps linear connect CLIENT_ID`");
            }
            for w in &list {
                print_workspace(w);
            }
        }
        LinearCmd::Teams { workspace: key } => {
            let w = workspace(session, o.id, Some(&key)).await?;
            let teams: Vec<LinearTeam> = session
                .call(None, Method::GET, &format!("{base}/{}/teams", w.id), None)
                .await?;
            for t in teams {
                println!("{:<8} {}  {}", t.key, t.name, t.id);
            }
        }
        LinearCmd::WebhookSecret { workspace: key } => {
            let w = workspace(session, o.id, Some(&key)).await?;
            let s = secret(None, "The webhook's signing secret: ")?;
            let w: LinearWorkspace = session
                .call(
                    None,
                    Method::PUT,
                    &format!("{base}/{}/webhook", w.id),
                    Some(&json!({ "secret": s })),
                )
                .await?;
            print_workspace(&w);
        }
        LinearCmd::Disconnect { workspace: key } => {
            let w = workspace(session, o.id, Some(&key)).await?;
            let _: () = session
                .call(None, Method::DELETE, &format!("{base}/{}", w.id), None)
                .await?;
            println!("disconnected {}", w.name);
        }
    }
    Ok(())
}

fn print_workspace(w: &LinearWorkspace) {
    let hook = match w.webhook {
        LinearWebhook::Registered => "webhook registered".to_owned(),
        LinearWebhook::Manual => "webhook added by hand".to_owned(),
        LinearWebhook::None => match &w.webhook_url {
            Some(u) => format!(
                "no webhook: polled; add one in Linear for Issues at {u}, then `anastroctl apps linear webhook-secret {}`",
                w.url_key
            ),
            None => "no webhook: polled".to_owned(),
        },
    };
    let by = w
        .connected_by
        .as_deref()
        .map(|b| format!(", by {b}"))
        .unwrap_or_default();
    println!("{}  {} ({})  {hook}{by}", w.id, w.name, w.url_key);
}

pub async fn teams(
    session: &Session,
    flag: Option<&str>,
    project_name: &str,
    cmd: Option<LinearTeamCmd>,
) -> anyhow::Result<()> {
    let o = org(session, flag).await?;
    let p = project(session, &o, project_name).await?;
    let base = format!("/v1/projects/{}/linear-teams", p.id);
    match cmd.unwrap_or(LinearTeamCmd::List) {
        LinearTeamCmd::List => {
            let list: Vec<LinearTeam> = session.call(None, Method::GET, &base, None).await?;
            if list.is_empty() {
                println!("no Linear teams: `anastroctl project linear-team add KEY`");
            }
            for t in list {
                println!("{:<8} {}  {}", t.key, t.name, t.id);
            }
        }
        LinearTeamCmd::Add {
            team,
            workspace: key,
        } => {
            let w = workspace(session, o.id, key.as_deref()).await?;
            let t: LinearTeam = session
                .call(
                    None,
                    Method::POST,
                    &base,
                    Some(&json!({ "workspace": w.id, "team": team })),
                )
                .await?;
            println!("added {} ({})", t.key, t.name);
        }
        LinearTeamCmd::Rm { team } => {
            let _: () = session
                .call(None, Method::DELETE, &format!("{base}/{team}"), None)
                .await?;
            println!("removed {team}");
        }
        LinearTeamCmd::States { team } => {
            let states: Vec<LinearState> = session
                .call(None, Method::GET, &format!("{base}/{team}/states"), None)
                .await?;
            for s in states {
                println!("{:<20} {:<10} {}", s.name, s.kind, s.id);
            }
        }
    }
    Ok(())
}
