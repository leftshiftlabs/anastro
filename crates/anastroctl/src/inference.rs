//! `anastroctl inference`: linking accounts, gateway tokens, and a local
//! endpoint forwarding to the gateway over iroh (§17.2, §17.4).

use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use anastro_api_types::inference::{
    GatewayToken, InferenceAccount, InferenceLogin, IssuedToken, LinkOutcome, LoginStatus,
    TestResult, UsageEntry,
};
use anastro_iroh_transport::{API_ALPN, Client, Method};
use anyhow::{Context as _, bail};
use http_body_util::{BodyExt, Either, Full};
use hyper::body::{Bytes, Incoming};
use serde_json::{Value, json};
use time::format_description::well_known::Rfc3339;

use crate::remote::{self, Session};

#[derive(clap::Subcommand)]
pub enum Cmd {
    /// Inference accounts linked to your orgs: link, test, budget, remove.
    #[command(alias = "accounts")]
    Account {
        #[command(subcommand)]
        cmd: AccountCmd,
    },
    /// Personal gateway tokens for your own Pi sessions.
    #[command(alias = "tokens")]
    Token {
        #[command(subcommand)]
        cmd: TokenCmd,
    },
    /// Your usage, per day, account, thread and model.
    Usage {
        #[arg(long)]
        org: Option<String>,
        /// RFC 3339 (default: 30 days ago).
        #[arg(long)]
        since: Option<String>,
        /// Everyone's in the org (owners and admins).
        #[arg(long)]
        all: bool,
    },
    /// Serve the gateway on 127.0.0.1, forwarding over iroh as this device.
    ///
    /// Point Pi's OpenAI provider at http://<listen>/v1/inference (Anthropic:
    /// http://<listen>/v1/inference/anthropic), with any API key.
    Proxy {
        #[arg(long, default_value = "127.0.0.1:4141")]
        listen: SocketAddr,
        #[arg(long)]
        org: Option<String>,
    },
}

#[derive(clap::Subcommand)]
pub enum AccountCmd {
    /// Your orgs' accounts: status, plan, limits, last refresh.
    #[command(alias = "ls")]
    List {
        #[arg(long)]
        org: Option<String>,
    },
    /// Link an account to an org.
    ///
    /// `codex` prints a link and a one-time code and waits until it's
    /// entered; `openai` and `anthropic` read an API key from stdin or a
    /// prompt.
    Add {
        #[arg(value_enum)]
        kind: Kind,
        /// Org ID or name (default: your personal org, or your only one).
        #[arg(long)]
        org: Option<String>,
        #[arg(long)]
        label: Option<String>,
        /// Another OpenAI- or Anthropic-compatible API (https).
        #[arg(long)]
        base_url: Option<String>,
        /// Tokens per UTC day.
        #[arg(long)]
        budget: Option<i64>,
    },
    /// Move a Codex CLI login (~/.codex/auth.json) into an org.
    ///
    /// Refresh tokens rotate, so the local Codex CLI must log in again
    /// afterwards.
    Import {
        #[arg(value_enum)]
        kind: ImportKind,
        /// The Codex CLI's auth.json (default: ~/.codex/auth.json).
        path: Option<std::path::PathBuf>,
        #[arg(long)]
        org: Option<String>,
        #[arg(long)]
        label: Option<String>,
        /// Delete the local file once imported, so the two can't clash.
        #[arg(long)]
        clear_local: bool,
    },
    /// New credentials for an account, keeping its ID and the threads using it.
    ///
    /// A new device code, or a new API key from stdin or a prompt.
    Reauth { id: String },
    /// A tiny streamed request through the account.
    Test {
        id: String,
        #[arg(long)]
        model: Option<String>,
    },
    /// Make an account its org's default for new threads.
    Default { id: String },
    /// Rename an account, or set its daily token budget (0 removes it).
    Set {
        id: String,
        #[arg(long)]
        label: Option<String>,
        #[arg(long)]
        budget: Option<i64>,
    },
    /// Delete an account's credentials.
    #[command(alias = "rm")]
    Delete { id: String },
}

#[derive(clap::Subcommand)]
pub enum TokenCmd {
    /// Make a personal gateway token for your own Pi sessions; prints it, once.
    Create {
        #[arg(long)]
        org: Option<String>,
        /// How long it lasts, e.g. 12h (at most inference.token_ttl.personal_max).
        #[arg(long)]
        ttl: Option<humantime::Duration>,
        /// Accounts it may use, in order (default: any in the org).
        #[arg(long = "account")]
        accounts: Vec<String>,
        /// Models it may call (default: any).
        #[arg(long = "model")]
        models: Vec<String>,
    },
    /// Your personal tokens that haven't expired.
    #[command(alias = "ls")]
    List,
    /// Revoke a personal token.
    Revoke { id: String },
}

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum Kind {
    /// A ChatGPT plan, through the Codex backend (codex-oauth).
    Codex,
    /// An OpenAI API key (openai-api-key).
    Openai,
    /// An Anthropic API key (anthropic-api-key).
    Anthropic,
}

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum ImportKind {
    Codex,
}

impl Kind {
    fn api(self) -> &'static str {
        match self {
            Self::Codex => "codex-oauth",
            Self::Openai => "openai-api-key",
            Self::Anthropic => "anthropic-api-key",
        }
    }
}

pub async fn run(session: &Session, cmd: Cmd) -> anyhow::Result<()> {
    match cmd {
        Cmd::Account { cmd } => account(session, cmd).await,
        Cmd::Token { cmd } => token(session, cmd).await,
        Cmd::Usage { org, since, all } => usage(session, org, since, all).await,
        Cmd::Proxy { .. } => unreachable!("proxy runs from main"),
    }
}

async fn account(session: &Session, cmd: AccountCmd) -> anyhow::Result<()> {
    match cmd {
        AccountCmd::List { org } => list(session, org).await,
        AccountCmd::Add {
            kind,
            org,
            label,
            base_url,
            budget,
        } => {
            let api_key = match kind {
                Kind::Codex => None,
                _ => Some(crate::secrets::read_value("API key")?),
            };
            let body = json!({ "org": org, "kind": kind.api(), "label": label, "api_key": api_key,
                               "base_url": base_url, "daily_token_budget": budget });
            let out: LinkOutcome = session
                .call(None, Method::POST, "/v1/inference/accounts", Some(&body))
                .await?;
            finish(session, out).await
        }
        AccountCmd::Import {
            kind: ImportKind::Codex,
            path,
            org,
            label,
            clear_local,
        } => {
            let path = path.unwrap_or_else(|| {
                std::env::home_dir()
                    .unwrap_or_default()
                    .join(".codex/auth.json")
            });
            let auth: Value = serde_json::from_slice(
                &std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?,
            )
            .with_context(|| format!("parsing {}", path.display()))?;
            let body =
                json!({ "org": org, "kind": "codex-oauth", "label": label, "codex_auth": auth });
            let out: LinkOutcome = session
                .call(None, Method::POST, "/v1/inference/accounts", Some(&body))
                .await?;
            finish(session, out).await?;
            if clear_local {
                std::fs::remove_file(&path)
                    .with_context(|| format!("removing {}", path.display()))?;
                println!(
                    "removed {}; run `codex login` to use the Codex CLI again",
                    path.display()
                );
            } else {
                println!(
                    "the login moved here: run `codex login` before using the Codex CLI again, or the next refresh on either side breaks the other (or pass --clear-local)"
                );
            }
            Ok(())
        }
        AccountCmd::Reauth { id } => {
            let account: InferenceAccount = session
                .call(
                    None,
                    Method::GET,
                    &format!("/v1/inference/accounts/{id}"),
                    None,
                )
                .await?;
            let body = if account.kind == "codex-oauth" {
                json!({})
            } else {
                json!({ "api_key": crate::secrets::read_value("API key")? })
            };
            let out: LinkOutcome = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/inference/accounts/{id}/reauth"),
                    Some(&body),
                )
                .await?;
            finish(session, out).await
        }
        AccountCmd::Test { id, model } => {
            let r: TestResult = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/inference/accounts/{id}/test"),
                    Some(&json!({ "model": model })),
                )
                .await?;
            match r.detail {
                None => println!("ok: {} answered in {} ms", r.model, r.latency_ms),
                Some(d) => bail!("{}: {d}", r.model),
            }
            Ok(())
        }
        AccountCmd::Default { id } => {
            let a: InferenceAccount = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/inference/accounts/{id}/default"),
                    None,
                )
                .await?;
            println!("{} is the default for new threads", a.label);
            Ok(())
        }
        AccountCmd::Set { id, label, budget } => {
            let a: InferenceAccount = session
                .call(
                    None,
                    Method::PATCH,
                    &format!("/v1/inference/accounts/{id}"),
                    Some(&json!({ "label": label, "daily_token_budget": budget })),
                )
                .await?;
            print_accounts(&[a]);
            Ok(())
        }
        AccountCmd::Delete { id } => {
            let () = session
                .call(
                    None,
                    Method::DELETE,
                    &format!("/v1/inference/accounts/{id}"),
                    None,
                )
                .await?;
            println!("removed {id}");
            Ok(())
        }
    }
}

async fn token(session: &Session, cmd: TokenCmd) -> anyhow::Result<()> {
    match cmd {
        TokenCmd::Create {
            org,
            ttl,
            accounts,
            models,
        } => {
            let body = json!({ "org": org, "ttl_seconds": ttl.map(|t| t.as_secs()),
                               "accounts": accounts, "models": models });
            let t: IssuedToken = session
                .call(None, Method::POST, "/v1/inference/tokens", Some(&body))
                .await?;
            eprintln!(
                "token {} expires {}; it's shown only once",
                t.id,
                t.expires_at.format(&Rfc3339)?
            );
            println!("{}", t.token);
            Ok(())
        }
        TokenCmd::List => {
            let tokens: Vec<GatewayToken> = session
                .call(None, Method::GET, "/v1/inference/tokens", None)
                .await?;
            for t in tokens {
                println!(
                    "{}  org {}  expires {}{}",
                    t.id,
                    t.org,
                    t.expires_at.format(&Rfc3339)?,
                    if t.revoked_at.is_some() {
                        "  revoked"
                    } else {
                        ""
                    }
                );
            }
            Ok(())
        }
        TokenCmd::Revoke { id } => {
            let () = session
                .call(
                    None,
                    Method::DELETE,
                    &format!("/v1/inference/tokens/{id}"),
                    None,
                )
                .await?;
            println!("revoked {id}");
            Ok(())
        }
    }
}

async fn list(session: &Session, org: Option<String>) -> anyhow::Result<()> {
    let path = match org {
        Some(o) => format!("/v1/inference/accounts?org={}", query(&o)),
        None => "/v1/inference/accounts".into(),
    };
    let accounts: Vec<InferenceAccount> = session.call(None, Method::GET, &path, None).await?;
    if accounts.is_empty() {
        println!("no inference accounts; link one with `anastroctl inference account add`");
    }
    print_accounts(&accounts);
    Ok(())
}

fn print_accounts(accounts: &[InferenceAccount]) {
    for a in accounts {
        let status = serde_json::to_value(a.status)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default();
        let mut line = format!(
            "{}  {:<18} {:<20} {}",
            a.id,
            a.kind,
            a.label,
            if a.default {
                format!("{status} (default)")
            } else {
                status
            }
        );
        if let Some(until) = a.limited_until {
            line += &format!(" until {}", until.format(&Rfc3339).unwrap_or_default());
        }
        if let Some(plan) = &a.plan {
            line += &format!("  plan {plan}");
        }
        if let Some(email) = &a.email {
            line += &format!("  {email}");
        }
        if let Some(r) = a.last_refresh {
            line += &format!("  refreshed {}", r.format(&Rfc3339).unwrap_or_default());
        }
        println!("{line}");
        if let Some(d) = &a.status_detail {
            println!("    {d}");
        }
        if let Some(limits) = a.limits.as_object().filter(|l| !l.is_empty()) {
            let shown: Vec<String> = limits
                .iter()
                .filter(|(k, _)| k.contains("used-percent") || k.contains("remaining"))
                .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or_default()))
                .collect();
            if !shown.is_empty() {
                println!("    {}", shown.join("  "));
            }
        }
    }
}

/// Print what linking did; for a device code, show it and wait until it's
/// entered or expires.
async fn finish(session: &Session, out: LinkOutcome) -> anyhow::Result<()> {
    let login = match out {
        LinkOutcome::Linked { account } => {
            println!("linked {} ({})", account.label, account.id);
            return Ok(());
        }
        LinkOutcome::Pending { login } => login,
    };
    println!(
        "Open {} on any signed-in device and enter {}\n(expires {})",
        login.verification_uri,
        login.user_code,
        login.expires_at.format(&Rfc3339)?
    );
    loop {
        tokio::time::sleep(Duration::from_secs(3)).await;
        let state: InferenceLogin = session
            .call(
                None,
                Method::GET,
                &format!("/v1/inference/logins/{}", login.id),
                None,
            )
            .await?;
        match state.status {
            LoginStatus::Pending => {}
            LoginStatus::Linked => {
                println!(
                    "linked {} ({})",
                    state.label,
                    state.account.map(|a| a.to_string()).unwrap_or_default()
                );
                return Ok(());
            }
            LoginStatus::Expired | LoginStatus::Failed => bail!(
                "{}",
                state
                    .detail
                    .unwrap_or_else(|| "the login didn't complete".into())
            ),
        }
    }
}

async fn usage(
    session: &Session,
    org: Option<String>,
    since: Option<String>,
    all: bool,
) -> anyhow::Result<()> {
    let mut path = format!("/v1/inference/usage?all={all}");
    if let Some(s) = since {
        path += &format!("&since={}", query(&s));
    }
    if let Some(o) = org {
        path += &format!("&org={}", query(&o));
    }
    let rows: Vec<UsageEntry> = session.call(None, Method::GET, &path, None).await?;
    for r in rows {
        println!(
            "{}  {}  {:<24} {:>5} req  {:>9} in  {:>8} out{}",
            r.day,
            r.account,
            r.model,
            r.requests,
            r.input_tokens,
            r.output_tokens,
            r.thread
                .map(|t| format!("  thread {t}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

fn query(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The gateway paths the proxy forwards; nothing else of the cluster API is
/// reachable through it.
fn gateway_path(method: &hyper::Method, path: &str) -> bool {
    let path = path.split('?').next().unwrap_or(path);
    match *method {
        hyper::Method::POST => matches!(
            path,
            "/v1/inference/responses"
                | "/v1/inference/chat/completions"
                | "/v1/inference/messages"
                | "/v1/inference/anthropic/v1/messages"
        ),
        hyper::Method::GET => matches!(path, "/v1/inference/models" | "/v1/inference/usage"),
        _ => false,
    }
}

type ProxyBody = Either<Incoming, Full<Bytes>>;

fn local_error(status: u16, detail: &str) -> hyper::Response<ProxyBody> {
    hyper::Response::builder()
        .status(status)
        .header("content-type", "application/problem+json")
        .body(Either::Right(Full::new(Bytes::from(
            json!({ "type": "about:blank", "title": "anastroctl proxy", "status": status, "detail": detail })
                .to_string(),
        ))))
        .expect("valid response")
}

/// `anastroctl inference proxy` (§17.4): an OpenAI- and Anthropic-compatible
/// endpoint on loopback that forwards to the gateway as this device, so no
/// token is stored. Any local process can use it while it runs.
pub async fn proxy(
    client_file: &Path,
    context: Option<&str>,
    listen: SocketAddr,
    org: Option<String>,
) -> anyhow::Result<()> {
    if !listen.ip().is_loopback() {
        bail!("the proxy listens on loopback only");
    }
    let session = Session::open(client_file, context, remote::As::Device).await?;
    let connect = async || -> anyhow::Result<Client> {
        let mut last = None;
        for node in session.nodes(&[])? {
            match session.client(&node, API_ALPN).await {
                Ok(c) => return Ok(c),
                Err(e) => last = Some(e),
            }
        }
        Err(last.unwrap_or_else(|| anyhow::anyhow!("context has no nodes")))
    };
    let client = connect().await?;
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .with_context(|| format!("binding {listen}"))?;
    println!("forwarding http://{listen}/v1/inference to the cluster's gateway; Ctrl-C to stop");
    loop {
        let (stream, _) = tokio::select! {
            accepted = listener.accept() => accepted?,
            _ = tokio::signal::ctrl_c() => break,
        };
        let client = client.clone();
        let org = org.clone();
        tokio::spawn(async move {
            let service = hyper::service::service_fn(move |req: hyper::Request<Incoming>| {
                let client = client.clone();
                let org = org.clone();
                async move {
                    Ok::<_, std::convert::Infallible>(forward(&client, org.as_deref(), req).await)
                }
            });
            let io = hyper_util::rt::TokioIo::new(stream);
            if let Err(e) = hyper::server::conn::http1::Builder::new()
                .serve_connection(io, service)
                .await
            {
                eprintln!("proxy connection: {e}");
            }
        });
    }
    session.close().await;
    Ok(())
}

async fn forward(
    client: &Client,
    org: Option<&str>,
    req: hyper::Request<Incoming>,
) -> hyper::Response<ProxyBody> {
    let path = req
        .uri()
        .path_and_query()
        .map(|p| p.as_str().to_owned())
        .unwrap_or_default();
    if !gateway_path(req.method(), &path) {
        return local_error(404, "the proxy serves only /v1/inference endpoints");
    }
    let (parts, body) = req.into_parts();
    let body = match body.collect().await {
        Ok(b) => b.to_bytes(),
        Err(e) => return local_error(400, &format!("reading the request: {e}")),
    };
    let mut out = hyper::Request::builder()
        .method(parts.method)
        .uri(&path)
        .header(hyper::header::HOST, "anastro");
    for (k, v) in &parts.headers {
        // This device is the credential; whatever key the caller set is not.
        if matches!(
            k.as_str(),
            "authorization" | "x-api-key" | "host" | "connection" | "content-length"
        ) {
            continue;
        }
        out = out.header(k, v);
    }
    if let Some(org) = org {
        out = out.header("anastro-org", org);
    }
    let out = match out.body(Full::new(body)) {
        Ok(r) => r,
        Err(e) => return local_error(400, &e.to_string()),
    };
    match client.send_streaming(out).await {
        Ok(resp) => resp.map(Either::Left),
        Err(e) => local_error(502, &format!("reaching the cluster: {e:#}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_forwards_only_the_gateway() {
        assert!(gateway_path(
            &hyper::Method::POST,
            "/v1/inference/responses"
        ));
        assert!(gateway_path(
            &hyper::Method::POST,
            "/v1/inference/anthropic/v1/messages"
        ));
        assert!(gateway_path(
            &hyper::Method::GET,
            "/v1/inference/usage?all=true"
        ));
        assert!(!gateway_path(&hyper::Method::POST, "/v1/inference/tokens"));
        assert!(!gateway_path(&hyper::Method::GET, "/v1/inference/accounts"));
        assert!(!gateway_path(&hyper::Method::DELETE, "/v1/cluster/nodes"));
    }
}
