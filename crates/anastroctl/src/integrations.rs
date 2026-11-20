//! `anastroctl apps github`, `git` and `secrets` (§19.8): the GitHub App, its
//! installations and project repositories, git settings, and 1Password
//! connections, bindings, approvals and saves. Values never pass through
//! here, but a service account token on its way in, read from stdin.

use std::time::Duration;

use anastro_api_types::integrations::{
    AppManifest, AuthorizeUrl, AvailableRepo, ClaimedInstallations, GitSettings, GithubApp,
    GithubCommitEmail, GithubInstallation, GithubUserLink, InstallUrl, OpConnection, OpItem,
    OpItemFields, ProjectRepo, ProjectSecrets, SecretApproval, SecretBinding, SecretSave,
    SecretSettings,
};
use anastro_iroh_transport::Method;
use anyhow::{Context as _, bail};
use clap::{Subcommand, ValueEnum};
use serde_json::{Value, json};
use time::format_description::well_known::Rfc3339;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::orgs::{org, project};
use crate::remote::Session;

#[derive(Subcommand)]
pub enum GithubCmd {
    /// The cluster's GitHub App (cluster admins).
    Setup {
        #[command(subcommand)]
        cmd: AppCmd,
    },
    /// The app's installations on GitHub accounts, linked to the org.
    #[command(alias = "installations")]
    Installation {
        #[command(subcommand)]
        cmd: InstallationCmd,
    },
    /// Your linked GitHub account, and the email your commits use.
    #[command(alias = "user")]
    Account {
        #[command(subcommand)]
        cmd: UserCmd,
    },
}

#[derive(Subcommand)]
pub enum InstallationCmd {
    /// The org's installations; with --all, every installation of the app.
    #[command(alias = "ls")]
    List {
        #[arg(long)]
        all: bool,
    },
    /// Install the app on a GitHub account for this org.
    ///
    /// Opens the link, and links the installation once GitHub has it,
    /// vouched for by your linked GitHub account.
    Add,
    /// Link an installation to the org by its ID (cluster admins).
    Link { installation: i64 },
    /// Unlink an installation: the org's projects lose its repositories.
    Unlink { installation: i64 },
}

#[derive(Subcommand)]
pub enum AppCmd {
    /// Register the app with GitHub's manifest flow.
    ///
    /// Opens a page on this machine that posts the manifest to GitHub, and
    /// finishes when GitHub sends the browser back.
    Create {
        /// Register it under this GitHub organization (default: your account).
        #[arg(long)]
        github_org: Option<String>,
        #[arg(long)]
        name: Option<String>,
        /// Ask for administration: write, for branch rulesets (§19.2).
        #[arg(long)]
        administration: bool,
        /// Let other GitHub accounts install it, such as your organizations
        /// when the app is yours.
        #[arg(long)]
        public: bool,
    },
    /// Register an app made by hand.
    Import {
        #[arg(long)]
        app_id: i64,
        /// Its private key (PEM).
        #[arg(long)]
        private_key: std::path::PathBuf,
        #[arg(long)]
        client_id: Option<String>,
        /// Files holding the client and webhook secrets.
        #[arg(long)]
        client_secret: Option<std::path::PathBuf>,
        #[arg(long)]
        webhook_secret: Option<std::path::PathBuf>,
    },
    /// The app, its bot, and whether webhooks are on.
    Status,
    /// Forget the app, after deleting it on GitHub or to make another.
    ///
    /// Its installations, the repositories projects have through them,
    /// linked accounts and minted tokens go with it.
    #[command(alias = "rm")]
    Remove {
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand)]
pub enum UserCmd {
    /// Link your GitHub account through the app, in a browser on this machine.
    Link,
    /// The linked account, and the name and email commits use.
    Status,
    /// The emails commits can use, the current one marked.
    ///
    /// With an address, use it (one of your verified GitHub emails).
    Email {
        address: Option<String>,
        /// Go back to the account's no-reply address.
        #[arg(long, conflicts_with = "address")]
        noreply: bool,
    },
    /// The name commits use.
    ///
    /// With a name, use it instead of your GitHub profile's.
    Name {
        name: Option<String>,
        /// Go back to your GitHub profile's name.
        #[arg(long, conflicts_with = "name")]
        profile: bool,
    },
    /// Unlink your GitHub account.
    Unlink,
}

#[derive(Subcommand)]
pub enum ReposCmd {
    /// The project's repositories (the default).
    #[command(alias = "ls")]
    List,
    /// What the org's installations cover, which the project can add.
    Available,
    /// Add `owner/repo` from the org's installations.
    Add {
        repo: String,
        /// Read-write; otherwise read-only.
        #[arg(long)]
        write: bool,
    },
    /// Remove a repository; credentials minted for it are revoked.
    #[command(alias = "rm")]
    Remove { repo: String },
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Author {
    Bot,
    User,
    Fixed,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Committer {
    Bot,
    Author,
}

#[derive(clap::Args)]
pub struct GitArgs {
    #[arg(long, value_enum)]
    pub author: Option<Author>,
    #[arg(long)]
    pub author_name: Option<String>,
    #[arg(long)]
    pub author_email: Option<String>,
    #[arg(long, value_enum)]
    pub committer: Option<Committer>,
    #[arg(long)]
    pub branch_prefix: Option<String>,
    /// Replaces the trailers: `Co-authored-by: {user.name} <{user.github_email}>`.
    #[arg(long = "trailer")]
    pub trailers: Vec<String>,
    #[arg(long)]
    pub no_trailers: bool,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum ApprovalArg {
    None,
    FirstUse,
    EveryUse,
}

#[derive(Subcommand)]
pub enum OnePasswordCmd {
    /// Connect a 1Password service account, its token on stdin (or a prompt).
    ///
    /// `op service-account create … | anastroctl org 1password connect`.
    Connect {
        /// Only for your own threads and machines.
        #[arg(long)]
        personal: bool,
        /// The vaults the org may use (default: all the token sees).
        #[arg(long = "vault")]
        vaults: Vec<String>,
        /// Where agents save secrets (§19.7).
        #[arg(long)]
        write_vault: Option<String>,
        #[arg(long)]
        label: Option<String>,
    },
    /// The org's connections and your personal ones.
    #[command(alias = "ls")]
    List,
    /// Change a connection's vaults or write vault.
    Set {
        id: String,
        #[arg(long = "vault")]
        vaults: Vec<String>,
        /// Empty for none.
        #[arg(long)]
        write_vault: Option<String>,
    },
    /// Delete a connection: its bindings go, and machines lose those secrets.
    #[command(alias = "rm")]
    Delete { id: String },
    /// Items in a connection's vault, by name.
    Items { connection: String, vault: String },
    /// An item's fields and their references.
    Fields {
        connection: String,
        vault: String,
        item: String,
    },
}

#[derive(Subcommand)]
pub enum SecretsCmd {
    /// Names, sources and when they were last resolved; never values.
    #[command(alias = "ls")]
    List,
    /// Bind a name to `op://vault/item/field` in the project.
    Bind {
        name: String,
        reference: String,
        #[arg(long, value_enum, default_value = "none")]
        approval: ApprovalArg,
        #[arg(long)]
        connection: Option<String>,
    },
    /// Remove a binding.
    Unbind { name: String },
    /// Machines waiting for a binding's approval.
    Approvals,
    /// Approve (or --deny) a machine's use of a binding.
    Approve {
        approval: String,
        #[arg(long)]
        deny: bool,
    },
    /// What agents saved, and what waits for approval.
    Saves,
    /// Approve (or --reject) a pending save.
    ApproveSave {
        save: String,
        #[arg(long)]
        reject: bool,
        /// Save it under another name.
        #[arg(long)]
        name: Option<String>,
        /// Save it to another enabled vault of its connection.
        #[arg(long)]
        vault: Option<String>,
    },
}

fn when(t: Option<time::OffsetDateTime>) -> String {
    t.and_then(|t| t.format(&Rfc3339).ok())
        .unwrap_or_else(|| "-".into())
}

/// A tiny HTTP server on loopback for GitHub's redirect back to this machine:
/// `/` serves `page`, and the first `/callback?…` ends it with its query.
fn serve_redirect(
    listener: tokio::net::TcpListener,
    page: String,
) -> tokio::task::JoinHandle<anyhow::Result<Vec<(String, String)>>> {
    tokio::spawn(async move {
        loop {
            let (mut s, _) = listener.accept().await?;
            let mut buf = vec![0u8; 8192];
            let n = s.read(&mut buf).await?;
            let req = String::from_utf8_lossy(&buf[..n]);
            let target = req.split_whitespace().nth(1).unwrap_or("/").to_owned();
            let (path, query) = target.split_once('?').unwrap_or((&target, ""));
            let done = path == "/callback";
            let body = if done {
                "Done: you can close this tab and go back to anastroctl.\n".to_owned()
            } else {
                page.clone()
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: {}; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                if done { "text/plain" } else { "text/html" },
                body.len()
            );
            s.write_all(resp.as_bytes()).await?;
            if done {
                return Ok(query
                    .split('&')
                    .filter_map(|kv| kv.split_once('='))
                    .map(|(k, v)| (k.to_owned(), unescape(v)))
                    .collect());
            }
        }
    })
}

async fn local_listener() -> anyhow::Result<(tokio::net::TcpListener, u16)> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    Ok((listener, port))
}

fn unescape(v: &str) -> String {
    let b = v.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%' && i + 2 < b.len())
            .then(|| std::str::from_utf8(&b[i + 1..i + 3]).ok())
            .flatten()
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match (hex, b[i]) {
            (Some(c), _) => {
                out.push(c);
                i += 3;
                continue;
            }
            (None, b'+') => out.push(b' '),
            (None, c) => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub(crate) fn open_browser(url: &str) {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(opener)
        .arg(url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

async fn wait(
    task: tokio::task::JoinHandle<anyhow::Result<Vec<(String, String)>>>,
) -> anyhow::Result<Vec<(String, String)>> {
    tokio::time::timeout(Duration::from_secs(15 * 60), task)
        .await
        .context("gave up waiting for GitHub after 15 minutes")??
}

/// Wait for a redirect to land in the tunnel's redirect store (§11.5), and
/// take its code: once, with the claim secret only this client holds.
async fn claim_redirect(session: &Session, state: &str, claim: &str) -> anyhow::Result<String> {
    let v = claim_landed(session, "/v1/redirects/claim", state, claim, "GitHub").await?;
    let r: anastro_api_types::integrations::ClaimedRedirect = serde_json::from_value(v)?;
    if let Some(e) = r.error {
        bail!(
            "GitHub said {e}{}",
            r.error_description
                .map(|d| format!(": {d}"))
                .unwrap_or_default()
        );
    }
    r.code.context("GitHub's redirect had no code")
}

/// Claim what landed in the redirect store at `path`, polling until the
/// browser comes back. The page it lands on shows a one-time code, which
/// binds the claim to that browser: ask for it then.
pub(crate) async fn claim_landed(
    session: &Session,
    path: &str,
    state: &str,
    claim: &str,
    provider: &str,
) -> anyhow::Result<Value> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15 * 60);
    let mut verifier: Option<String> = None;
    loop {
        let body = json!({ "state": state, "claim": claim, "verifier": verifier });
        match session
            .call::<Value>(None, Method::POST, path, Some(&body))
            .await
        {
            // 202 (no body yet) until the browser comes back.
            Ok(v) if !v.is_null() => return Ok(v),
            Ok(_) => {}
            Err(e) => match e
                .downcast_ref::<anastro_dwfsd::control::Status>()
                .map(|s| s.code.as_u16())
            {
                Some(428) if verifier.is_none() => {
                    let code = tokio::task::spawn_blocking(|| -> anyhow::Result<String> {
                        eprint!("Type the code the browser shows: ");
                        let mut line = String::new();
                        std::io::stdin().read_line(&mut line)?;
                        Ok(line.trim().to_owned())
                    })
                    .await??;
                    if code.is_empty() {
                        bail!("no code: start again");
                    }
                    verifier = Some(code);
                    continue;
                }
                Some(403) => bail!("that isn't the code the browser showed: start again"),
                _ => return Err(e),
            },
        }
        if tokio::time::Instant::now() >= deadline {
            bail!("gave up waiting for {provider} after 15 minutes");
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

fn param<'a>(q: &'a [(String, String)], key: &str) -> anyhow::Result<&'a str> {
    q.iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
        .with_context(|| format!("GitHub's redirect had no {key}"))
}

fn print_app(a: &GithubApp) {
    println!("app:      {} ({}), ID {}", a.name, a.slug, a.app_id);
    println!("page:     {}", a.html_url);
    println!(
        "bot:      {} <{}>",
        a.bot,
        a.bot_email.as_deref().unwrap_or("-")
    );
    println!(
        "webhooks: {}",
        if a.webhooks {
            "on"
        } else {
            "off: no public hostname, PR status is polled"
        }
    );
}

fn print_installations(list: &[GithubInstallation]) {
    println!(
        "{:<12} {:<24} {:<13} {:<9} ORG",
        "ID", "ACCOUNT", "TYPE", "REPOS"
    );
    for i in list {
        let state = if i.removed {
            " (removed)"
        } else if i.suspended {
            " (suspended)"
        } else {
            ""
        };
        println!(
            "{:<12} {:<24} {:<13} {:<9} {}{state}",
            i.id,
            i.account,
            i.account_type,
            i.repository_selection,
            i.org.map(|o| o.to_string()).unwrap_or_else(|| "-".into())
        );
    }
}

pub async fn github(session: &Session, flag: Option<&str>, cmd: GithubCmd) -> anyhow::Result<()> {
    match cmd {
        GithubCmd::Setup {
            cmd: AppCmd::Remove { yes },
        } => {
            let a: GithubApp = session
                .call(None, Method::GET, "/v1/integrations/github/app", None)
                .await?;
            if !yes {
                bail!(
                    "this forgets {} with its installations, the repositories projects have \
                     through them and linked accounts; pass --yes to remove it",
                    a.name
                );
            }
            session
                .call::<Value>(None, Method::DELETE, "/v1/integrations/github/app", None)
                .await?;
            println!(
                "removed {} from Anastro; you can now create or import another GitHub App",
                a.name
            );
        }
        GithubCmd::Setup {
            cmd: AppCmd::Status,
        } => {
            let a: GithubApp = session
                .call(None, Method::GET, "/v1/integrations/github/app", None)
                .await?;
            print_app(&a);
        }
        GithubCmd::Setup {
            cmd:
                AppCmd::Create {
                    github_org,
                    name,
                    administration,
                    public,
                },
        } => {
            let (listener, port) = local_listener().await?;
            let m: AppManifest = session
                .call(
                    None,
                    Method::POST,
                    "/v1/integrations/github/app/manifest",
                    Some(&json!({
                        "redirect_url": format!("http://127.0.0.1:{port}/callback"),
                        "github_org": github_org,
                        "name": name,
                        "administration": administration,
                        "public": public,
                    })),
                )
                .await?;
            let page = format!(
                "<!doctype html><title>Anastro</title><body onload=\"document.forms[0].submit()\">\
                 <form method=\"post\" action=\"{}\"><input type=\"hidden\" name=\"manifest\" value=\"{}\">\
                 <button>Create the GitHub App</button></form>",
                html_escape(&m.post_url),
                html_escape(&m.manifest.to_string())
            );
            let task = serve_redirect(listener, page);
            let url = format!("http://127.0.0.1:{port}/");
            println!("Open {url} in a browser on this machine to create the app on GitHub.");
            open_browser(&url);
            let q = wait(task).await?;
            let state = m.state;
            if param(&q, "state")? != state {
                bail!("GitHub sent back another state");
            }
            let a: GithubApp = session
                .call(
                    None,
                    Method::POST,
                    "/v1/integrations/github/app/conversions",
                    Some(&json!({ "code": param(&q, "code")?, "state": state })),
                )
                .await?;
            print_app(&a);
            println!("next: install it for an org with `anastroctl apps github installation add`");
        }
        GithubCmd::Setup {
            cmd:
                AppCmd::Import {
                    app_id,
                    private_key,
                    client_id,
                    client_secret,
                    webhook_secret,
                },
        } => {
            let read = |p: &std::path::Path| {
                std::fs::read_to_string(p)
                    .map(|s| s.trim().to_owned())
                    .with_context(|| format!("reading {}", p.display()))
            };
            let body = json!({
                "app_id": app_id,
                "private_key": read(&private_key)?,
                "client_id": client_id,
                "client_secret": client_secret.as_deref().map(read).transpose()?,
                "webhook_secret": webhook_secret.as_deref().map(read).transpose()?,
            });
            let a: GithubApp = session
                .call(
                    None,
                    Method::PUT,
                    "/v1/integrations/github/app",
                    Some(&body),
                )
                .await?;
            print_app(&a);
        }
        GithubCmd::Installation {
            cmd: InstallationCmd::List { all },
        } => {
            let list: Vec<GithubInstallation> = if all {
                session
                    .call(
                        None,
                        Method::GET,
                        "/v1/integrations/github/installations",
                        None,
                    )
                    .await?
            } else {
                let o = org(session, flag).await?;
                session
                    .call(
                        None,
                        Method::GET,
                        &format!("/v1/orgs/{}/github/installations", o.id),
                        None,
                    )
                    .await?
            };
            print_installations(&list);
        }
        GithubCmd::Installation {
            cmd: InstallationCmd::Add,
        } => {
            let o = org(session, flag).await?;
            let i: InstallUrl = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/orgs/{}/github/install", o.id),
                    None,
                )
                .await?;
            println!(
                "Install the app for {} here; this links it when you're done:\n{}",
                o.name, i.url
            );
            open_browser(&i.url);
            let claim = format!("/v1/orgs/{}/github/installations/claim", o.id);
            let body = json!({ "state": i.state });
            // The install's state lasts an hour.
            for _ in 0..720 {
                tokio::time::sleep(Duration::from_secs(5)).await;
                let c: ClaimedInstallations = session
                    .call(None, Method::POST, &claim, Some(&body))
                    .await?;
                if !c.linked.is_empty() {
                    print_installations(&c.linked);
                    return Ok(());
                }
            }
            bail!("GitHub had no new installation within the hour: run this again");
        }
        GithubCmd::Installation {
            cmd: InstallationCmd::Link { installation },
        } => {
            let o = org(session, flag).await?;
            let i: GithubInstallation = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/orgs/{}/github/installations", o.id),
                    Some(&json!({ "installation_id": installation })),
                )
                .await?;
            print_installations(&[i]);
        }
        GithubCmd::Installation {
            cmd: InstallationCmd::Unlink { installation },
        } => {
            let o = org(session, flag).await?;
            session
                .call::<Value>(
                    None,
                    Method::DELETE,
                    &format!("/v1/orgs/{}/github/installations/{installation}", o.id),
                    None,
                )
                .await?;
            println!("unlinked {installation} from {}", o.name);
        }
        GithubCmd::Account {
            cmd: UserCmd::Status,
        } => {
            let u: GithubUserLink = session
                .call(None, Method::GET, "/v1/integrations/github/user", None)
                .await?;
            println!(
                "{} ({}), commits as {} <{}>",
                u.login, u.github_id, u.name, u.email
            );
        }
        GithubCmd::Account {
            cmd: UserCmd::Email { address, noreply },
        } => {
            if address.is_none() && !noreply {
                let u: GithubUserLink = session
                    .call(None, Method::GET, "/v1/integrations/github/user", None)
                    .await?;
                let list: Vec<GithubCommitEmail> = session
                    .call(
                        None,
                        Method::GET,
                        "/v1/integrations/github/user/emails",
                        None,
                    )
                    .await?;
                for e in list {
                    let mark = if e.email.eq_ignore_ascii_case(&u.email) {
                        "*"
                    } else {
                        " "
                    };
                    let note = if e.noreply {
                        " (no-reply)"
                    } else if e.primary {
                        " (primary)"
                    } else {
                        ""
                    };
                    println!("{mark} {}{note}", e.email);
                }
            } else {
                let u: GithubUserLink = session
                    .call(
                        None,
                        Method::PATCH,
                        "/v1/integrations/github/user",
                        Some(&json!({ "commit_email": address })),
                    )
                    .await?;
                println!("commits as {}", u.email);
            }
        }
        GithubCmd::Account {
            cmd: UserCmd::Name { name, profile },
        } => {
            let u: GithubUserLink = if name.is_none() && !profile {
                session
                    .call(None, Method::GET, "/v1/integrations/github/user", None)
                    .await?
            } else {
                session
                    .call(
                        None,
                        Method::PATCH,
                        "/v1/integrations/github/user",
                        Some(&json!({ "commit_name": name })),
                    )
                    .await?
            };
            let note = if u.name == u.profile_name {
                " (GitHub profile)"
            } else {
                ""
            };
            println!("commits as {}{note}", u.name);
        }
        GithubCmd::Account {
            cmd: UserCmd::Unlink,
        } => {
            session
                .call::<Value>(None, Method::DELETE, "/v1/integrations/github/user", None)
                .await?;
            println!("unlinked");
        }
        GithubCmd::Account { cmd: UserCmd::Link } => {
            let (listener, port) = local_listener().await?;
            let task = serve_redirect(listener, "waiting for GitHub…".into());
            let a: AuthorizeUrl = session
                .call(
                    None,
                    Method::POST,
                    "/v1/integrations/github/user/authorize",
                    Some(&json!({
                        "redirect_uri": format!("http://127.0.0.1:{port}/callback"),
                        "client": "cli",
                    })),
                )
                .await?;
            let code = match &a.claim {
                // The tunnel's hooks hostname takes GitHub's redirect, from a
                // browser anywhere; this claims it over iroh (§11.5).
                Some(claim) => {
                    task.abort();
                    println!("Authorize the app on GitHub, in any browser:\n{}", a.url);
                    open_browser(&a.url);
                    claim_redirect(session, &a.state, claim).await?
                }
                None => {
                    println!(
                        "Authorize the app on GitHub in a browser on this machine:\n{}",
                        a.url
                    );
                    open_browser(&a.url);
                    let q = wait(task).await?;
                    if param(&q, "state")? != a.state {
                        bail!("GitHub sent back another state");
                    }
                    param(&q, "code")?.to_owned()
                }
            };
            let u: GithubUserLink = session
                .call(
                    None,
                    Method::POST,
                    "/v1/integrations/github/user",
                    Some(&json!({ "code": code, "state": a.state })),
                )
                .await?;
            println!(
                "linked GitHub account {}, commits as {} <{}>",
                u.login, u.name, u.email
            );
        }
    }
    Ok(())
}

pub async fn repos(
    session: &Session,
    flag: Option<&str>,
    project_name: &str,
    cmd: Option<ReposCmd>,
) -> anyhow::Result<()> {
    let o = org(session, flag).await?;
    let p = project(session, &o, project_name).await?;
    let base = format!("/v1/projects/{}/repos", p.id);
    match cmd.unwrap_or(ReposCmd::List) {
        ReposCmd::List => {
            let list: Vec<ProjectRepo> = session.call(None, Method::GET, &base, None).await?;
            println!("{:<40} {:<6} INSTALLATION", "REPO", "ACCESS");
            for r in list {
                println!(
                    "{:<40} {:<6} {}",
                    r.repo,
                    if r.write { "write" } else { "read" },
                    r.installation_id
                );
            }
        }
        ReposCmd::Available => {
            let list: Vec<AvailableRepo> = session
                .call(None, Method::GET, &format!("{base}/available"), None)
                .await?;
            println!("{:<40} {:<8} INSTALLATION", "REPO", "VISIBILITY");
            for r in list {
                println!(
                    "{:<40} {:<8} {}",
                    r.repo,
                    if r.private { "private" } else { "public" },
                    r.installation_id
                );
            }
        }
        ReposCmd::Add { repo, write } => {
            let r: ProjectRepo = session
                .call(
                    None,
                    Method::POST,
                    &base,
                    Some(&json!({ "repo": repo, "write": write })),
                )
                .await?;
            println!(
                "{} added to {} ({})",
                r.repo,
                p.name,
                if r.write { "read-write" } else { "read-only" }
            );
        }
        ReposCmd::Remove { repo } => {
            session
                .call::<Value>(None, Method::DELETE, &format!("{base}/{repo}"), None)
                .await?;
            println!("{repo} removed from {}", p.name);
        }
    }
    Ok(())
}

pub async fn git(session: &Session, flag: Option<&str>, cmd: GitArgs) -> anyhow::Result<()> {
    let GitArgs {
        author,
        author_name,
        author_email,
        committer,
        branch_prefix,
        trailers,
        no_trailers,
    } = cmd;
    let o = org(session, flag).await?;
    let path = format!("/v1/orgs/{}/git", o.id);
    let mut s: GitSettings = session.call(None, Method::GET, &path, None).await?;
    let changed = author.is_some()
        || author_name.is_some()
        || author_email.is_some()
        || committer.is_some()
        || branch_prefix.is_some()
        || !trailers.is_empty()
        || no_trailers;
    if changed {
        use anastro_api_types::integrations::{GitAuthor, GitCommitter};
        if let Some(a) = author {
            s.author = match a {
                Author::Bot => GitAuthor::Bot,
                Author::User => GitAuthor::User,
                Author::Fixed => GitAuthor::Fixed,
            };
        }
        if author_name.is_some() {
            s.author_name = author_name;
        }
        if author_email.is_some() {
            s.author_email = author_email;
        }
        if let Some(c) = committer {
            s.committer = match c {
                Committer::Bot => GitCommitter::Bot,
                Committer::Author => GitCommitter::Author,
            };
        }
        if let Some(p) = branch_prefix {
            s.branch_prefix = p;
        }
        if no_trailers || !trailers.is_empty() {
            s.trailers = trailers;
        }
        s = session
            .call(None, Method::PUT, &path, Some(&serde_json::to_value(&s)?))
            .await?;
    }
    println!("{}", serde_json::to_string_pretty(&s)?);
    Ok(())
}

async fn connection(
    session: &Session,
    org_id: uuid::Uuid,
    key: &str,
) -> anyhow::Result<OpConnection> {
    let all: Vec<OpConnection> = session
        .call(
            None,
            Method::GET,
            &format!("/v1/orgs/{org_id}/secrets/connections"),
            None,
        )
        .await?;
    all.into_iter()
        .find(|c| c.id.to_string() == key || c.label == key)
        .with_context(|| format!("no connection {key:?}"))
}

fn print_connection(c: &OpConnection) {
    let vaults: Vec<String> = c
        .vaults
        .iter()
        .map(|v| {
            let w = if c.write_vault.as_deref() == Some(v.id.as_str()) {
                " (write)"
            } else {
                ""
            };
            format!("{}{}{w}", v.name, if v.enabled { "" } else { " (off)" })
        })
        .collect();
    println!(
        "{}  {:<16} {:<8} {}{}",
        c.id,
        c.label,
        if c.user.is_some() { "personal" } else { "org" },
        vaults.join(", "),
        match c.status {
            anastro_api_types::integrations::ConnectionStatus::Broken => format!(
                "  BROKEN: {}",
                c.status_detail.as_deref().unwrap_or("reconnect it")
            ),
            _ => String::new(),
        }
    );
}

pub async fn one_password(
    session: &Session,
    flag: Option<&str>,
    cmd: OnePasswordCmd,
) -> anyhow::Result<()> {
    let o = org(session, flag).await?;
    let conns = format!("/v1/orgs/{}/secrets/connections", o.id);
    match cmd {
        OnePasswordCmd::Connect {
            personal,
            vaults,
            write_vault,
            label,
        } => {
            let token = crate::secrets::read_value("1Password service account token")?;
            let c: OpConnection = session
                .call(
                    None,
                    Method::POST,
                    &conns,
                    Some(&json!({
                        "token": token,
                        "personal": personal,
                        "vaults": (!vaults.is_empty()).then_some(vaults),
                        "write_vault": write_vault,
                        "label": label,
                    })),
                )
                .await?;
            print_connection(&c);
        }
        OnePasswordCmd::List => {
            let all: Vec<OpConnection> = session.call(None, Method::GET, &conns, None).await?;
            for c in &all {
                print_connection(c);
            }
        }
        OnePasswordCmd::Set {
            id,
            vaults,
            write_vault,
        } => {
            let c = connection(session, o.id, &id).await?;
            let c: OpConnection = session
                .call(
                    None,
                    Method::PATCH,
                    &format!("{conns}/{}", c.id),
                    Some(&json!({
                        "vaults": (!vaults.is_empty()).then_some(vaults),
                        "write_vault": write_vault,
                    })),
                )
                .await?;
            print_connection(&c);
        }
        OnePasswordCmd::Delete { id } => {
            let c = connection(session, o.id, &id).await?;
            session
                .call::<Value>(None, Method::DELETE, &format!("{conns}/{}", c.id), None)
                .await?;
            println!(
                "disconnected {}; delete its service account in 1Password too",
                c.label
            );
        }
        OnePasswordCmd::Items {
            connection: key,
            vault,
        } => {
            let c = connection(session, o.id, &key).await?;
            let items: Vec<OpItem> = session
                .call(
                    None,
                    Method::GET,
                    &format!("{conns}/{}/vaults/{}/items", c.id, seg(&vault)),
                    None,
                )
                .await?;
            for i in items {
                println!("{:<28} {:<16} {}", i.id, i.category, i.title);
            }
        }
        OnePasswordCmd::Fields {
            connection: key,
            vault,
            item,
        } => {
            let c = connection(session, o.id, &key).await?;
            let f: OpItemFields = session
                .call(
                    None,
                    Method::GET,
                    &format!(
                        "{conns}/{}/vaults/{}/items/{}",
                        c.id,
                        seg(&vault),
                        seg(&item)
                    ),
                    None,
                )
                .await?;
            for field in f.fields {
                println!("{}", field.reference);
            }
        }
    }
    Ok(())
}

pub async fn secrets(
    session: &Session,
    flag: Option<&str>,
    project_name: &str,
    cmd: SecretsCmd,
) -> anyhow::Result<()> {
    let o = org(session, flag).await?;
    let p = project(session, &o, project_name).await?;
    let project_path = |p: uuid::Uuid, rest: &str| format!("/v1/projects/{p}/{rest}");
    match cmd {
        SecretsCmd::Bind {
            name,
            reference,
            approval,
            connection: key,
        } => {
            let connection = match key {
                Some(k) => Some(connection(session, o.id, &k).await?.id),
                None => None,
            };
            let b: SecretBinding = session
                .call(
                    None,
                    Method::PUT,
                    &project_path(p.id, &format!("secrets/{}", seg(&name))),
                    Some(&json!({
                        "reference": reference,
                        "connection": connection,
                        "approval": match approval {
                            ApprovalArg::None => "none",
                            ApprovalArg::FirstUse => "first-use",
                            ApprovalArg::EveryUse => "every-use",
                        },
                    })),
                )
                .await?;
            println!(
                "{} → {} (approval: {})",
                b.name,
                b.reference,
                b.approval.as_str()
            );
        }
        SecretsCmd::Unbind { name } => {
            session
                .call::<Value>(
                    None,
                    Method::DELETE,
                    &project_path(p.id, &format!("secrets/{}", seg(&name))),
                    None,
                )
                .await?;
            println!("unbound {name}");
        }
        SecretsCmd::List => {
            let s: ProjectSecrets = session
                .call(None, Method::GET, &project_path(p.id, "secrets"), None)
                .await?;
            println!(
                "{:<28} {:<11} {:<26} SOURCE",
                "NAME", "APPROVAL", "LAST RESOLVED"
            );
            for b in &s.bindings {
                println!(
                    "{:<28} {:<11} {:<26} {}{}",
                    b.name,
                    b.approval.as_str(),
                    when(b.last_resolved_at),
                    b.reference,
                    if b.created_item {
                        " (saved by an agent)"
                    } else {
                        ""
                    }
                );
            }
            for n in &s.needed {
                println!(
                    "{:<28} {:<11} {:<26} UNBOUND: this project needs it",
                    n.name,
                    "-",
                    when(Some(n.last_seen))
                );
            }
            println!(
                "agents may save: {}{}",
                if s.settings.allow_save { "yes" } else { "no" },
                if s.settings.allow_save {
                    format!(" (approval: {:?})", s.settings.save_approval).to_lowercase()
                } else {
                    String::new()
                }
            );
        }
        SecretsCmd::Approvals => {
            let list: Vec<SecretApproval> = session
                .call(
                    None,
                    Method::GET,
                    &project_path(p.id, "secret-approvals"),
                    None,
                )
                .await?;
            for a in list {
                println!(
                    "{}  {:<28} machine {}  {}",
                    a.id,
                    a.name,
                    a.machine,
                    when(Some(a.created_at))
                );
            }
        }
        SecretsCmd::Approve { approval, deny } => {
            let a: SecretApproval = session
                .call(
                    None,
                    Method::POST,
                    &project_path(p.id, &format!("secret-approvals/{}", seg(&approval))),
                    Some(&json!({ "approve": !deny })),
                )
                .await?;
            println!("{} for machine {}: {:?}", a.name, a.machine, a.status);
        }
        SecretsCmd::Saves => {
            let list: Vec<SecretSave> = session
                .call(None, Method::GET, &project_path(p.id, "secret-saves"), None)
                .await?;
            for s in list {
                println!(
                    "{}  {:<28} {:<16} {:?}  {}",
                    s.id,
                    s.name,
                    s.kind,
                    s.status,
                    s.reference.as_deref().unwrap_or("")
                );
                if let Some(c) = &s.command {
                    println!("    from: {c}");
                }
                if let Some(e) = &s.error {
                    println!("    error: {e}");
                }
            }
        }
        SecretsCmd::ApproveSave {
            save,
            reject,
            name,
            vault,
        } => {
            let s: SecretSave = session
                .call(
                    None,
                    Method::POST,
                    &project_path(p.id, &format!("secret-saves/{}", seg(&save))),
                    Some(&json!({ "approve": !reject, "name": name, "vault": vault })),
                )
                .await?;
            println!("{}: {:?}", s.name, s.status);
        }
    }
    Ok(())
}

/// Whether a project's agents may save secrets, and whether a save needs
/// approval (§19.7): printed, after any change asked for.
pub async fn secret_settings(
    session: &Session,
    p: &anastro_api_types::orgs::Project,
    allow_save: Option<bool>,
    save_approval: Option<String>,
) -> anyhow::Result<()> {
    let current: ProjectSecrets = session
        .call(
            None,
            Method::GET,
            &format!("/v1/projects/{}/secrets", p.id),
            None,
        )
        .await?;
    let mut s: SecretSettings = current.settings;
    if allow_save.is_some() || save_approval.is_some() {
        if let Some(a) = allow_save {
            s.allow_save = a;
        }
        if let Some(a) = save_approval {
            s.save_approval = serde_json::from_value(json!(a))?;
        }
        s = session
            .call(
                None,
                Method::PUT,
                &format!("/v1/projects/{}/secret-settings", p.id),
                Some(&serde_json::to_value(&s)?),
            )
            .await?;
    }
    println!(
        "agents saving secrets in {}: {}, approval {}",
        p.name,
        if s.allow_save { "on" } else { "off" },
        serde_json::to_value(s.save_approval)?
            .as_str()
            .unwrap_or_default()
    );
    Ok(())
}

/// A path segment, percent-encoded.
fn seg(s: &str) -> String {
    let mut out = String::new();
    for &c in s.as_bytes() {
        if c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b'~') {
            out.push(c as char);
        } else {
            out.push_str(&format!("%{c:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_values_unescape() {
        assert_eq!(unescape("a%2Fb+c"), "a/b c");
        assert_eq!(unescape("abc"), "abc");
        assert_eq!(seg("Anastro – acme"), "Anastro%20%E2%80%93%20acme");
    }
}
