//! `anastroctl connector` (§19.9): the org's connectors, remote MCP servers
//! that threads use as tools, and your connection to each. Not
//! `anastroctl mcp serve`, which is Anastro's own MCP server. A client secret
//! on its way in is read from a file, and a header's value can come from
//! stdin (`Name: -`).

use anastro_api_types::mcp::{McpAuthorization, McpServer, McpTool};
use anastro_iroh_transport::Method;
use anyhow::{Context as _, bail};
use clap::Subcommand;
use serde_json::{Value, json};

use crate::integrations::open_browser;
use crate::orgs::org;
use crate::remote::Session;

#[derive(Subcommand)]
pub enum Cmd {
    /// The org's servers, and your status on each.
    #[command(alias = "ls")]
    List,
    /// Add a server (org owners and admins).
    ///
    /// It's checked first: it must answer, with the header if one is given,
    /// or describe its OAuth.
    Add {
        /// 1–32 lowercase letters, digits and dashes; its tools are
        /// mcp__<name>__<tool>.
        name: String,
        /// Authentication: none, header, user_header or oauth.
        #[arg(long)]
        auth: Option<String>,
        /// Its Streamable HTTP endpoint (https://…).
        url: String,
        /// A header everyone in the org shares, `Name: value`; `Name: -`
        /// reads the value from stdin.
        #[arg(long)]
        header: Option<String>,
        /// An OAuth client registered by hand, when the server's authorization
        /// server doesn't register clients itself.
        #[arg(long)]
        client_id: Option<String>,
        /// A file holding that client's secret.
        #[arg(long)]
        client_secret_file: Option<std::path::PathBuf>,
        /// Only these projects may use it (repeat); default: all.
        #[arg(short = 'p', long = "project")]
        projects: Vec<String>,
    },
    /// Edit a server in place. Omitted fields keep their current values.
    Edit {
        name: String,
        #[arg(long)]
        new_name: Option<String>,
        #[arg(long)]
        url: Option<String>,
        #[arg(long)]
        auth: Option<String>,
        #[arg(long)]
        header: Option<String>,
        #[arg(long)]
        client_id: Option<String>,
        #[arg(long)]
        client_secret_file: Option<std::path::PathBuf>,
        /// Replace the allowed projects. Use --all-projects to clear restrictions.
        #[arg(short = 'p', long = "project", conflicts_with = "all_projects")]
        projects: Vec<String>,
        #[arg(long)]
        all_projects: bool,
    },
    /// Browse resources and prompts, or read/get one, using your own credential.
    Request {
        name: String,
        /// resources/list, resources/templates/list, resources/read, prompts/list, prompts/get.
        method: String,
        #[arg(long, default_value = "{}")]
        params: String,
    },
    /// Connect your account: prints the authorization URL to open.
    ///
    /// The authorization server sends the browser back to the cluster's UI.
    Connect {
        name: String,
        /// Set your own header credential: `Name: value` or `Name: -` for stdin.
        #[arg(long)]
        header: Option<String>,
        /// Don't try to open a browser.
        #[arg(long)]
        no_open: bool,
    },
    /// The server's tools, as you see them.
    Tools { name: String },
    /// Delete your connection to the server.
    Disconnect { name: String },
    /// Delete the server, and everyone's connection to it (org owners and admins).
    #[command(alias = "rm")]
    Delete { name: String },
}

async fn server(session: &Session, flag: Option<&str>, name: &str) -> anyhow::Result<McpServer> {
    let o = org(session, flag).await?;
    let servers: Vec<McpServer> = session
        .call(
            None,
            Method::GET,
            &format!("/v1/orgs/{}/mcp-servers", o.id),
            None,
        )
        .await?;
    servers
        .into_iter()
        .find(|s| s.name == name || s.id.to_string() == name)
        .with_context(|| format!("{} has no MCP server {name:?}", o.name))
}

fn header(arg: &str) -> anyhow::Result<Value> {
    let Some((name, value)) = arg.split_once(':') else {
        bail!("--header is `Name: value`");
    };
    let value = match value.trim() {
        "-" => {
            let mut v = String::new();
            std::io::stdin().read_line(&mut v)?;
            v.trim().to_owned()
        }
        v => v.to_owned(),
    };
    Ok(json!({ "name": name.trim(), "value": value }))
}

fn status(s: &McpServer) -> &str {
    match s.status.as_str() {
        "needs_auth" => "needs auth",
        "not_connected" => "not connected",
        other => other,
    }
}

pub async fn run(session: &Session, flag: Option<&str>, cmd: Cmd) -> anyhow::Result<()> {
    match cmd {
        Cmd::List => {
            let o = org(session, flag).await?;
            let servers: Vec<McpServer> = session
                .call(
                    None,
                    Method::GET,
                    &format!("/v1/orgs/{}/mcp-servers", o.id),
                    None,
                )
                .await?;
            if servers.is_empty() {
                println!("{} has no MCP servers", o.name);
                return Ok(());
            }
            println!("{:<20} {:<7} {:<14} URL", "NAME", "AUTH", "STATUS");
            for s in &servers {
                println!("{:<20} {:<7} {:<14} {}", s.name, s.auth, status(s), s.url);
            }
        }
        Cmd::Add {
            name,
            auth,
            url,
            header: h,
            client_id,
            client_secret_file,
            projects,
        } => {
            let o = org(session, flag).await?;
            let client_secret = client_secret_file
                .map(|p| {
                    std::fs::read_to_string(&p)
                        .with_context(|| format!("reading {}", p.display()))
                        .map(|s| s.trim().to_owned())
                })
                .transpose()?;
            let s: McpServer = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/orgs/{}/mcp-servers", o.id),
                    Some(&json!({
                        "name": name,
                        "auth": auth,
                        "url": url,
                        "header": h.as_deref().map(header).transpose()?,
                        "client_id": client_id,
                        "client_secret": client_secret,
                        "projects": projects,
                    })),
                )
                .await?;
            println!("added {} to {} ({})", s.name, o.name, s.auth);
            if s.auth == "oauth" {
                println!(
                    "each person connects their account: anastroctl connector connect {}",
                    s.name
                );
            }
        }
        Cmd::Edit {
            name,
            new_name,
            url,
            auth,
            header: h,
            client_id,
            client_secret_file,
            projects,
            all_projects,
        } => {
            let s = server(session, flag, &name).await?;
            let client_secret = client_secret_file
                .map(std::fs::read_to_string)
                .transpose()?
                .map(|s| s.trim().to_owned());
            let projects = if all_projects {
                Some(Vec::new())
            } else if projects.is_empty() {
                None
            } else {
                Some(projects)
            };
            let s: McpServer = session.call(None, Method::PATCH, &format!("/v1/mcp-servers/{}",s.id), Some(&json!({"name":new_name,"url":url,"auth":auth,"header":h.as_deref().map(header).transpose()?,"client_id":client_id,"client_secret":client_secret,"projects":projects}))).await?;
            println!("updated {} ({})", s.name, s.auth);
        }
        Cmd::Request {
            name,
            method,
            params,
        } => {
            let s = server(session, flag, &name).await?;
            let params: Value = serde_json::from_str(&params).context("--params must be JSON")?;
            let result: Value = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/mcp-servers/{}/catalog", s.id),
                    Some(&json!({"server":s.name,"method":method,"params":params})),
                )
                .await?;
            println!("{}", serde_json::to_string_pretty(&result)?);
        }
        Cmd::Connect {
            name,
            no_open,
            header: h,
        } => {
            let s = server(session, flag, &name).await?;
            if let Some(h) = h {
                session
                    .call::<Value>(
                        None,
                        Method::PUT,
                        &format!("/v1/mcp-servers/{}/connection", s.id),
                        Some(&header(&h)?),
                    )
                    .await?;
                println!("connected to {}", s.name);
                return Ok(());
            }
            let a: McpAuthorization = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/mcp-servers/{}/connect", s.id),
                    Some(&json!({ "client": "cli" })),
                )
                .await?;
            println!(
                "Open this to connect {} (it comes back to {}):\n{}",
                s.name, a.redirect_uri, a.authorization_url
            );
            if !no_open {
                open_browser(&a.authorization_url);
            }
            // With the tunnel, the redirect lands on the hooks hostname and
            // this claims it over iroh (§11.5); without it, the UI proxy's
            // callback finishes in the browser.
            if let (Some(state), Some(claim)) = (a.state, a.claim) {
                let connected = claim_connection(session, &state, &claim).await?;
                println!("connected to {connected}");
            }
        }
        Cmd::Tools { name } => {
            let s = server(session, flag, &name).await?;
            let tools: Vec<McpTool> = session
                .call(
                    None,
                    Method::GET,
                    &format!("/v1/mcp-servers/{}/tools", s.id),
                    None,
                )
                .await?;
            for t in tools {
                match t.description {
                    Some(d) => println!("{:<40} {}", t.name, d.lines().next().unwrap_or_default()),
                    None => println!("{}", t.name),
                }
            }
        }
        Cmd::Disconnect { name } => {
            let s = server(session, flag, &name).await?;
            session
                .call::<Value>(
                    None,
                    Method::DELETE,
                    &format!("/v1/mcp-servers/{}/connection", s.id),
                    None,
                )
                .await?;
            println!("disconnected from {}", s.name);
        }
        Cmd::Delete { name } => {
            let s = server(session, flag, &name).await?;
            session
                .call::<Value>(
                    None,
                    Method::DELETE,
                    &format!("/v1/mcp-servers/{}", s.id),
                    None,
                )
                .await?;
            println!("removed {}", s.name);
        }
    }
    Ok(())
}

/// Wait for a connector's authorization to land in the tunnel's redirect
/// store, and have `apid` finish connecting with it: once, with the claim
/// secret only this client holds.
async fn claim_connection(session: &Session, state: &str, claim: &str) -> anyhow::Result<String> {
    let body = json!({ "state": state, "claim": claim });
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15 * 60);
    loop {
        // 202 (no body) until the browser comes back.
        let v: Value = session
            .call(None, Method::POST, "/v1/mcp/oauth/claim", Some(&body))
            .await?;
        if let Some(server) = v.get("server").and_then(Value::as_str) {
            return Ok(server.to_owned());
        }
        if tokio::time::Instant::now() > deadline {
            bail!("gave up waiting for the authorization after 15 minutes");
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_headers() {
        assert_eq!(
            header("Authorization: Bearer k:1").unwrap(),
            json!({ "name": "Authorization", "value": "Bearer k:1" })
        );
        assert!(header("Authorization").is_err());
    }
}
