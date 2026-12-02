//! `anastroctl inference`: linking accounts, gateway tokens, and a local
//! endpoint forwarding to the gateway over iroh (§17.2, §17.4).

use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::net::SocketAddr;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use anastro_api_types::inference::{
    AccountUsage, GatewayToken, InferenceAccount, InferenceLogin, IssuedToken, LinkOutcome,
    LoginStatus, ResetOutcome, ResetResult, TestResult, UsageEntry, UsageProbe,
};
use anastro_iroh_transport::{API_ALPN, Client, Method};
use anyhow::{Context as _, bail};
use http_body_util::{BodyExt, Either, Full, Limited};
use hyper::body::{Body, Bytes, Frame, Incoming, SizeHint};
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::{Method as HttpMethod, Request, Response, StatusCode};
use serde_json::{Value, json};
use time::format_description::well_known::Rfc3339;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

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
    /// http://<listen>/v1/inference/anthropic), using the generated credential.
    Proxy {
        #[arg(long, default_value = "127.0.0.1:4141")]
        listen: SocketAddr,
        #[arg(long)]
        org: Option<String>,
        /// Write the one-run API credential here (default: a private temporary file).
        #[arg(long)]
        credential_file: Option<PathBuf>,
    },
}

#[derive(clap::Subcommand)]
pub enum AccountCmd {
    /// Your orgs' accounts: status, plan, usage, reset credits, last refresh.
    #[command(alias = "ls")]
    List {
        #[arg(long)]
        org: Option<String>,
    },
    /// Link an account to an org.
    ///
    /// `codex` prints a link and a one-time code and waits until it's
    /// entered; `claude` and `antigravity` print a sign-in link and read the
    /// code their page shows; `openai` and `anthropic` read an API key from
    /// stdin or a prompt.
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
        /// For `claude`: paste a token from `claude setup-token` instead of
        /// signing in. It can't read the plan's usage or redeem resets.
        #[arg(long)]
        setup_token: bool,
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
    /// A new device code or sign-in, or a new API key from stdin or a prompt.
    Reauth {
        id: String,
        /// For a Claude account: paste a token from `claude setup-token`
        /// instead of signing in.
        #[arg(long)]
        setup_token: bool,
    },
    /// Read the account's plan usage and reset credits from its provider now.
    Usage { id: String },
    /// Redeem one of the account's reset credits: the provider refills the
    /// limits it covers, and threads its limit paused resume.
    Reset {
        id: String,
        /// Which reset (an ID from `account list`); default: the provider's next.
        #[arg(long)]
        credit: Option<String>,
    },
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
    /// A Claude subscription through Claude Code: sign in with your Claude
    /// account, then paste the code Claude's page shows (or pass
    /// --setup-token).
    Claude,
    /// A Google account's Antigravity plan, through Antigravity's own agent:
    /// sign in at the Google link, then paste the code Antigravity's page shows.
    Antigravity,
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
            Self::Claude => "claude-code",
            Self::Antigravity => "antigravity",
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
            setup_token,
        } => {
            let api_key = match kind {
                Kind::Codex | Kind::Claude | Kind::Antigravity => None,
                _ => Some(crate::secrets::read_value("API key")?),
            };
            let claude_token = if matches!(kind, Kind::Claude) && setup_token {
                Some(crate::secrets::read_value(
                    "Claude subscription token (claude setup-token)",
                )?)
            } else {
                None
            };
            let body = json!({ "org": org, "kind": kind.api(), "label": label, "api_key": api_key,
                               "claude_token": claude_token, "base_url": base_url, "daily_token_budget": budget });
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
        AccountCmd::Reauth { id, setup_token } => {
            let account: InferenceAccount = session
                .call(
                    None,
                    Method::GET,
                    &format!("/v1/inference/accounts/{id}"),
                    None,
                )
                .await?;
            let body = if account.kind == "codex-oauth" || account.kind == "antigravity" {
                json!({})
            } else if account.kind == "claude-code" && setup_token {
                json!({ "claude_token": crate::secrets::read_value("Claude subscription token (claude setup-token)")? })
            } else if account.kind == "claude-code" {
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
        AccountCmd::Usage { id } => {
            let a: InferenceAccount = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/inference/accounts/{id}/usage"),
                    None,
                )
                .await?;
            print_accounts(&[a]);
            Ok(())
        }
        AccountCmd::Reset { id, credit } => {
            let r: ResetResult = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/inference/accounts/{id}/reset"),
                    Some(&json!({ "credit": credit })),
                )
                .await?;
            println!(
                "{}",
                match r.outcome {
                    ResetOutcome::Reset =>
                        "reset: the limits are refilled, and threads they paused resume",
                    ResetOutcome::NothingToReset => "nothing was used up, so the credit was kept",
                    ResetOutcome::AlreadyRedeemed => "an earlier attempt already redeemed it",
                    ResetOutcome::NoCredit => "no reset credit to redeem",
                }
            );
            print_accounts(&[r.account]);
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
        if let Some(u) = &a.usage {
            print_usage(u);
        } else if let Some(limits) = a.limits.as_object().filter(|l| !l.is_empty()) {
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

fn print_usage(u: &AccountUsage) {
    let when = |t: &time::OffsetDateTime| t.format(&Rfc3339).unwrap_or_default();
    for w in &u.windows {
        let mut line = format!("    {:<18} {:>3.0}% used", w.label, w.used_percent);
        if let Some(r) = &w.resets_at {
            line += &format!("  resets {}", when(r));
        }
        println!("{line}");
    }
    if let Some(c) = u.reset_credits.as_ref().filter(|c| c.available > 0) {
        let mut line = format!(
            "    {} reset credit{}",
            c.available,
            if c.available == 1 { "" } else { "s" }
        );
        if let Some(e) = &c.next_expires_at {
            line += &format!(", next expires {}", when(e));
        }
        println!("{line}");
        for o in &c.options {
            println!(
                "      {}  {} (×{}): {}",
                o.id, o.label, o.available, o.description
            );
        }
    }
    match (u.probe, &u.detail) {
        (UsageProbe::Ok, _) => {
            if let Some(t) = &u.checked_at {
                println!("    usage as of {}", when(t));
            }
        }
        (_, Some(d)) => println!("    usage: {d}"),
        (_, None) => {}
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
    if login.kind == "claude-code" {
        println!(
            "Open this link on any device and sign in with your Claude account:\n\n  {}\n\nClaude's page then shows a code. (expires {})",
            login.verification_uri,
            login.expires_at.format(&Rfc3339)?
        );
        let code = crate::secrets::read_value("Code from Claude's page (or its address)")?;
        let _: InferenceLogin = session
            .call(
                None,
                Method::POST,
                &format!("/v1/inference/logins/{}/code", login.id),
                Some(&json!({ "code": code.trim() })),
            )
            .await?;
    } else if login.kind == "antigravity" {
        eprintln!(
            "Note: Google's terms restrict third-party access to Antigravity and it has suspended accounts over it. \
             Anastro only runs Google's own agent, but that is no guarantee. Everyone in the org will use this Google account.\n"
        );
        println!(
            "Open this link on any device and sign in with Google:\n\n  {}\n\nAntigravity's page then shows a code. (expires {})",
            login.verification_uri,
            login.expires_at.format(&Rfc3339)?
        );
        let code = crate::secrets::read_value("Code from Antigravity's page (or its address)")?;
        let _: InferenceLogin = session
            .call(
                None,
                Method::POST,
                &format!("/v1/inference/logins/{}/code", login.id),
                Some(&json!({ "code": code.trim() })),
            )
            .await?;
    } else {
        println!(
            "Open {} on any signed-in device and enter {}\n(expires {})",
            login.verification_uri,
            login.user_code,
            login.expires_at.format(&Rfc3339)?
        );
    }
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

/// Pi sends the whole conversation on each turn. Match the gateway's limit,
/// but enforce it before allocating the request body locally.
const MAX_REQUEST: usize = 64 << 20;
/// A local process should not be able to turn one device into an unbounded
/// number of simultaneous billable calls.
const MAX_CONCURRENT: usize = 8;

/// Keeps a concurrency slot until Hyper finishes the response stream or the
/// local caller disconnects. Releasing it when the response headers arrive
/// would not limit long-running model streams.
struct PermitBody<B> {
    inner: Pin<Box<B>>,
    _permit: OwnedSemaphorePermit,
}

impl<B> Body for PermitBody<B>
where
    B: Body<Data = Bytes>,
{
    type Data = B::Data;
    type Error = B::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        self.inner.as_mut().poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

type ProxyBody = Either<PermitBody<Incoming>, Full<Bytes>>;

fn local_error(status: StatusCode, detail: &str) -> Response<ProxyBody> {
    Response::builder()
        .status(status)
        .header("content-type", "application/problem+json")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(Either::Right(Full::new(Bytes::from(
            json!({ "type": "about:blank", "title": "anastroctl proxy", "status": status.as_u16(), "detail": detail })
                .to_string(),
        ))))
        .expect("valid response")
}

fn empty(status: StatusCode) -> Response<ProxyBody> {
    Response::builder()
        .status(status)
        .header(header::CACHE_CONTROL, "no-store")
        .body(Either::Right(Full::new(Bytes::new())))
        .expect("valid response")
}

fn random_credential() -> anyhow::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("random: {e}"))?;
    Ok(data_encoding::BASE64URL_NOPAD.encode(&bytes))
}

/// A mode-0600 file is the handoff between the proxy and native SDKs. Its
/// contents never appear in a URL, terminal output, HTTP response, or log.
struct CredentialFile {
    path: PathBuf,
    _file: File,
}

impl CredentialFile {
    fn create(path: Option<PathBuf>, credential: &str) -> anyhow::Result<Self> {
        let path = match path {
            Some(path) => path,
            None => {
                let mut suffix = [0u8; 16];
                getrandom::fill(&mut suffix).map_err(|e| anyhow::anyhow!("random: {e}"))?;
                std::env::temp_dir().join(format!(
                    "anastroctl-inference-{}-{}.token",
                    std::process::id(),
                    data_encoding::HEXLOWER.encode(&suffix)
                ))
            }
        };
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .with_context(|| format!("creating credential file {}", path.display()))?;
        if let Err(error) = file
            .write_all(credential.as_bytes())
            .and_then(|()| file.write_all(b"\n"))
            .and_then(|()| file.sync_all())
        {
            drop(file);
            let _ = std::fs::remove_file(&path);
            return Err(error)
                .with_context(|| format!("writing credential file {}", path.display()));
        }
        Ok(Self { path, _file: file })
    }
}

impl Drop for CredentialFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[derive(Clone)]
struct ProxySecurity {
    host: String,
    origin: String,
    credential: Arc<str>,
}

impl ProxySecurity {
    fn new(addr: SocketAddr, credential: String) -> Self {
        let host = addr.to_string();
        Self {
            origin: format!("http://{host}"),
            host,
            credential: credential.into(),
        }
    }

    fn header<'a>(headers: &'a HeaderMap, name: &'static str) -> Option<&'a str> {
        let mut values = headers.get_all(name).iter();
        let value = values.next()?.to_str().ok()?;
        values.next().is_none().then_some(value)
    }

    fn own_host(&self, headers: &HeaderMap) -> bool {
        Self::header(headers, "host") == Some(&self.host)
    }

    /// Browsers always attach Fetch Metadata to fetches and resource loads.
    /// Native SDKs attach none of it. Refuse partial metadata so a form,
    /// image, no-cors fetch, or request from another localhost port cannot
    /// become a device-authenticated model call.
    fn browser_request<B>(&self, req: &Request<B>) -> Result<bool, &'static str> {
        if !self.own_host(req.headers()) {
            return Err("this proxy answers only to its exact address");
        }
        let h = req.headers();
        let origin = Self::header(h, "origin");
        let site = Self::header(h, "sec-fetch-site");
        let mode = Self::header(h, "sec-fetch-mode");
        let dest = Self::header(h, "sec-fetch-dest");
        let browser = origin.is_some() || site.is_some() || mode.is_some() || dest.is_some();
        if !browser {
            return Ok(false);
        }
        if origin != Some(&self.origin)
            || site != Some("same-origin")
            || !matches!(mode, Some("cors" | "same-origin"))
            || dest != Some("empty")
        {
            return Err("browser requests need this proxy's exact same-origin provenance");
        }
        Ok(true)
    }

    fn has_credential(&self, headers: &HeaderMap) -> bool {
        let bearer = Self::header(headers, "authorization").and_then(|value| {
            value
                .strip_prefix("Bearer ")
                .or_else(|| value.strip_prefix("bearer "))
        });
        let api_key = Self::header(headers, "x-api-key");
        let custom = Self::header(headers, "x-anastro-proxy-token");
        let mut supplied = [bearer, api_key, custom].into_iter().flatten().peekable();
        supplied.peek().is_some() && supplied.all(|value| same(value.trim(), &self.credential))
    }

    fn preflight<B>(&self, req: &Request<B>) -> Response<ProxyBody> {
        if !self.own_host(req.headers()) {
            return local_error(
                StatusCode::FORBIDDEN,
                "this proxy answers only to its exact address",
            );
        }
        let h = req.headers();
        if Self::header(h, "origin") != Some(&self.origin)
            || Self::header(h, "sec-fetch-site") != Some("same-origin")
            || Self::header(h, "sec-fetch-mode") != Some("cors")
            || Self::header(h, "sec-fetch-dest") != Some("empty")
        {
            return local_error(StatusCode::FORBIDDEN, "cross-origin preflight is refused");
        }
        let Some(method) = Self::header(h, "access-control-request-method")
            .and_then(|m| HttpMethod::from_bytes(m.as_bytes()).ok())
        else {
            return local_error(
                StatusCode::BAD_REQUEST,
                "preflight is missing a valid method",
            );
        };
        let path = req.uri().path_and_query().map_or("", |p| p.as_str());
        if !gateway_path(&method, path) {
            return local_error(
                StatusCode::FORBIDDEN,
                "preflight method or path is not served here",
            );
        }
        let requested = Self::header(h, "access-control-request-headers").unwrap_or("");
        if requested
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .any(|name| {
                !matches!(
                    name.to_ascii_lowercase().as_str(),
                    "authorization" | "content-type" | "x-api-key" | "x-anastro-proxy-token"
                )
            })
        {
            return local_error(
                StatusCode::FORBIDDEN,
                "preflight requested a header the proxy does not allow",
            );
        }
        let mut response = empty(StatusCode::NO_CONTENT);
        let headers = response.headers_mut();
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_str(&self.origin).expect("origin is a header value"),
        );
        headers.insert(header::VARY, HeaderValue::from_static("Origin"));
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_str(method.as_str()).expect("method is a header value"),
        );
        if !requested.is_empty() {
            headers.insert(
                header::ACCESS_CONTROL_ALLOW_HEADERS,
                HeaderValue::from_str(requested).expect("validated request headers"),
            );
        }
        if Self::header(h, "access-control-request-private-network") == Some("true") {
            headers.insert(
                HeaderName::from_static("access-control-allow-private-network"),
                HeaderValue::from_static("true"),
            );
        }
        response
    }
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0, |different, (x, y)| different | (x ^ y))
            == 0
}

struct InferenceProxy {
    client: Client,
    org: Option<String>,
    security: ProxySecurity,
    concurrent: Arc<Semaphore>,
}

impl InferenceProxy {
    fn new(client: Client, org: Option<String>, security: ProxySecurity) -> Self {
        Self {
            client,
            org,
            security,
            concurrent: Arc::new(Semaphore::new(MAX_CONCURRENT)),
        }
    }

    async fn handle<B>(&self, req: Request<B>) -> Response<ProxyBody>
    where
        B: Body<Data = Bytes>,
        B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
    {
        if req.method() == HttpMethod::OPTIONS {
            return self.security.preflight(&req);
        }
        let browser = match self.security.browser_request(&req) {
            Ok(browser) => browser,
            Err(detail) => return local_error(StatusCode::FORBIDDEN, detail),
        };
        let path = req
            .uri()
            .path_and_query()
            .map(|p| p.as_str().to_owned())
            .unwrap_or_default();
        if !gateway_path(req.method(), &path) {
            return local_error(
                StatusCode::NOT_FOUND,
                "the proxy serves only /v1/inference model endpoints",
            );
        }
        if !self.security.has_credential(req.headers()) {
            return local_error(
                StatusCode::UNAUTHORIZED,
                "the proxy credential is missing or wrong",
            );
        }
        if req.method() == HttpMethod::POST && !json_content_type(req.headers()) {
            return local_error(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "model requests require application/json",
            );
        }
        if req
            .headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<usize>().ok())
            .is_some_and(|length| length > MAX_REQUEST)
        {
            return local_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "the request body is too large",
            );
        }
        let permit = match self.concurrent.clone().try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => {
                return local_error(
                    StatusCode::TOO_MANY_REQUESTS,
                    "too many inference requests are active",
                );
            }
        };
        let response = forward(&self.client, self.org.as_deref(), req, permit).await;
        if browser {
            allow_own_origin(response, &self.security.origin)
        } else {
            response
        }
    }
}

fn json_content_type(headers: &HeaderMap) -> bool {
    ProxySecurity::header(headers, "content-type")
        .and_then(|value| value.split(';').next())
        .is_some_and(|media_type| media_type.trim().eq_ignore_ascii_case("application/json"))
}

fn allow_own_origin(mut response: Response<ProxyBody>, origin: &str) -> Response<ProxyBody> {
    response
        .headers_mut()
        .remove(header::ACCESS_CONTROL_ALLOW_ORIGIN);
    response.headers_mut().insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_str(origin).expect("origin is a header value"),
    );
    response
        .headers_mut()
        .insert(header::VARY, HeaderValue::from_static("Origin"));
    response
}

/// `anastroctl inference proxy` (§17.4): an OpenAI- and Anthropic-compatible
/// endpoint on loopback that forwards to the gateway as this device, so no
/// long-lived gateway token is stored. Each run has a fresh local credential.
pub async fn proxy(
    client_file: &Path,
    context: Option<&str>,
    listen: SocketAddr,
    org: Option<String>,
    credential_file: Option<PathBuf>,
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
    let addr = listener.local_addr()?;
    let credential = random_credential()?;
    let credential_file = CredentialFile::create(credential_file, &credential)?;
    let proxy = Arc::new(InferenceProxy::new(
        client,
        org,
        ProxySecurity::new(addr, credential),
    ));
    println!("forwarding http://{addr}/v1/inference to the cluster's gateway; Ctrl-C to stop");
    println!(
        "API credential file (removed when the proxy stops): {}",
        credential_file.path.display()
    );
    loop {
        let (stream, _) = tokio::select! {
            accepted = listener.accept() => accepted?,
            _ = tokio::signal::ctrl_c() => break,
        };
        let proxy = proxy.clone();
        tokio::spawn(async move {
            let service = hyper::service::service_fn(move |req: hyper::Request<Incoming>| {
                let proxy = proxy.clone();
                async move { Ok::<_, std::convert::Infallible>(proxy.handle(req).await) }
            });
            let io = hyper_util::rt::TokioIo::new(stream);
            // SDKs routinely cancel streaming requests. The response body
            // owns its concurrency permit, so disconnecting releases it.
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(io, service)
                .await;
        });
    }
    session.close().await;
    Ok(())
}

async fn forward<B>(
    client: &Client,
    org: Option<&str>,
    req: Request<B>,
    permit: OwnedSemaphorePermit,
) -> Response<ProxyBody>
where
    B: Body<Data = Bytes>,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let path = req
        .uri()
        .path_and_query()
        .map(|p| p.as_str().to_owned())
        .unwrap_or_default();
    let (parts, body) = req.into_parts();
    let body = match Limited::new(body, MAX_REQUEST).collect().await {
        Ok(b) => b.to_bytes(),
        Err(e)
            if e.downcast_ref::<http_body_util::LengthLimitError>()
                .is_some() =>
        {
            return local_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "the request body is too large",
            );
        }
        Err(e) => {
            return local_error(
                StatusCode::BAD_REQUEST,
                &format!("reading the request: {e}"),
            );
        }
    };
    let mut out = Request::builder()
        .method(parts.method)
        .uri(&path)
        .header(hyper::header::HOST, "anastro");
    for (k, v) in &parts.headers {
        // This device is the upstream credential. Local proxy credentials,
        // browser provenance, cookies, and claimed forwarding identity stay
        // on this side of the trust boundary.
        if dropped_request_header(k) {
            continue;
        }
        out = out.header(k, v);
    }
    if let Some(org) = org {
        out = out.header("anastro-org", org);
    }
    let out = match out.body(Full::new(body)) {
        Ok(r) => r,
        Err(e) => return local_error(StatusCode::BAD_REQUEST, &e.to_string()),
    };
    match client.send_streaming(out).await {
        Ok(mut resp) => {
            for name in [
                header::SET_COOKIE,
                header::ACCESS_CONTROL_ALLOW_ORIGIN,
                header::ACCESS_CONTROL_ALLOW_HEADERS,
                header::ACCESS_CONTROL_ALLOW_METHODS,
                HeaderName::from_static("access-control-allow-private-network"),
            ] {
                resp.headers_mut().remove(name);
            }
            resp.map(|body| {
                Either::Left(PermitBody {
                    inner: Box::pin(body),
                    _permit: permit,
                })
            })
        }
        Err(e) => local_error(
            StatusCode::BAD_GATEWAY,
            &format!("reaching the cluster: {e:#}"),
        ),
    }
}

fn dropped_request_header(name: &HeaderName) -> bool {
    let name = name.as_str();
    matches!(
        name,
        "host"
            | "authorization"
            | "x-api-key"
            | "x-anastro-proxy-token"
            | "cookie"
            | "origin"
            | "referer"
            | "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "proxy-connection"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "content-length"
            | "forwarded"
            | "via"
            | "x-real-ip"
            | "anastro-org"
    ) || name.starts_with("sec-")
        || name.starts_with("access-control-")
        || name.starts_with("x-forwarded-")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use anastro_iroh_transport::{Endpoint, EndpointAddr, Handler, Options, SecretKey, bind};
    use axum::routing::post;

    const TOKEN: &str = "test-credential-that-is-not-used-outside-this-test";

    fn security() -> ProxySecurity {
        ProxySecurity::new("127.0.0.1:4141".parse().unwrap(), TOKEN.into())
    }

    fn request(method: HttpMethod, path: &str) -> Request<Full<Bytes>> {
        Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "127.0.0.1:4141")
            .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
            .body(Full::new(Bytes::new()))
            .unwrap()
    }

    fn browser_request(
        method: HttpMethod,
        path: &str,
        origin: &str,
        site: &str,
        mode: &str,
        destination: &str,
    ) -> Request<Full<Bytes>> {
        let mut req = request(method, path);
        let headers = req.headers_mut();
        headers.insert(header::ORIGIN, HeaderValue::from_str(origin).unwrap());
        headers.insert("sec-fetch-site", HeaderValue::from_str(site).unwrap());
        headers.insert("sec-fetch-mode", HeaderValue::from_str(mode).unwrap());
        headers.insert(
            "sec-fetch-dest",
            HeaderValue::from_str(destination).unwrap(),
        );
        req
    }

    async fn upstream(
        hits: Arc<AtomicUsize>,
    ) -> (Client, Endpoint, anastro_iroh_transport::ProtocolRouter) {
        let route_hits = hits.clone();
        let api = axum::Router::new().route(
            "/v1/inference/responses",
            post(move |headers: HeaderMap, body: Bytes| {
                let hits = route_hits.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    json!({
                        "authorization": headers.contains_key(header::AUTHORIZATION),
                        "api_key": headers.contains_key("x-api-key"),
                        "cookie": headers.contains_key(header::COOKIE),
                        "origin": headers.contains_key(header::ORIGIN),
                        "forwarded": headers.contains_key("forwarded")
                            || headers.contains_key("x-forwarded-for"),
                        "org": headers.get("anastro-org").and_then(|v| v.to_str().ok()),
                        "body": String::from_utf8_lossy(&body),
                    })
                    .to_string()
                }
            }),
        );
        let options = Options {
            listen: Some("127.0.0.1:0".parse().unwrap()),
            ..Default::default()
        };
        let node = bind(SecretKey::generate(), &options).await.unwrap();
        let addr = EndpointAddr::new(node.id()).with_ip_addr(node.bound_sockets()[0]);
        let node =
            anastro_iroh_transport::serve(node, vec![(API_ALPN, Handler::Router(api))], None);
        let local = bind(SecretKey::generate(), &options).await.unwrap();
        let client = Client::connect(&local, addr, API_ALPN).await.unwrap();
        (client, local, node)
    }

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

    #[test]
    fn browser_attack_request_shapes_are_refused() {
        let security = security();
        let endpoint = "/v1/inference/responses";
        let attacks = [
            // A public page using no-cors fetch, including PNA-capable browsers.
            browser_request(
                HttpMethod::POST,
                endpoint,
                "https://attacker.example",
                "cross-site",
                "no-cors",
                "empty",
            ),
            // A form POST cannot set the token, and its navigation shape is
            // rejected even if it originates at this listener.
            browser_request(
                HttpMethod::POST,
                endpoint,
                "http://127.0.0.1:4141",
                "same-origin",
                "navigate",
                "document",
            ),
            browser_request(
                HttpMethod::GET,
                "/v1/inference/models",
                "https://attacker.example",
                "cross-site",
                "no-cors",
                "image",
            ),
            // localhost is not interchangeable with the bound IP, and the
            // port is part of the origin.
            browser_request(
                HttpMethod::POST,
                endpoint,
                "http://localhost:4141",
                "same-site",
                "cors",
                "empty",
            ),
            browser_request(
                HttpMethod::POST,
                endpoint,
                "http://127.0.0.1:3000",
                "same-site",
                "cors",
                "empty",
            ),
        ];
        for req in attacks {
            assert!(security.browser_request(&req).is_err(), "{req:?}");
        }
    }

    #[test]
    fn native_and_same_origin_calls_need_the_fresh_credential() {
        let security = security();

        let native = request(HttpMethod::POST, "/v1/inference/responses");
        assert_eq!(security.browser_request(&native), Ok(false));
        assert!(security.has_credential(native.headers()));

        let same_origin = browser_request(
            HttpMethod::POST,
            "/v1/inference/responses",
            "http://127.0.0.1:4141",
            "same-origin",
            "cors",
            "empty",
        );
        assert_eq!(security.browser_request(&same_origin), Ok(true));
        assert!(security.has_credential(same_origin.headers()));

        let mut missing = request(HttpMethod::POST, "/v1/inference/responses");
        missing.headers_mut().remove(header::AUTHORIZATION);
        assert!(!security.has_credential(missing.headers()));

        let mut partial = request(HttpMethod::POST, "/v1/inference/responses");
        partial
            .headers_mut()
            .insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
        assert!(security.browser_request(&partial).is_err());

        // Knowing a credential does not let another origin replay it.
        let replay = browser_request(
            HttpMethod::POST,
            "/v1/inference/responses",
            "http://127.0.0.1:3000",
            "same-site",
            "cors",
            "empty",
        );
        assert!(security.has_credential(replay.headers()));
        assert!(security.browser_request(&replay).is_err());
    }

    #[test]
    fn json_endpoints_reject_simple_form_content_types() {
        for content_type in [
            "text/plain",
            "application/x-www-form-urlencoded",
            "multipart/form-data; boundary=x",
        ] {
            let mut req = request(HttpMethod::POST, "/v1/inference/responses");
            req.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_str(content_type).unwrap(),
            );
            assert!(!json_content_type(req.headers()), "{content_type}");
        }
        let mut req = request(HttpMethod::POST, "/v1/inference/responses");
        req.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
        assert!(json_content_type(req.headers()));
    }

    #[test]
    fn pna_preflight_is_explicit_and_origin_bound() {
        let security = security();
        let mut allowed = browser_request(
            HttpMethod::OPTIONS,
            "/v1/inference/responses",
            "http://127.0.0.1:4141",
            "same-origin",
            "cors",
            "empty",
        );
        allowed.headers_mut().insert(
            "access-control-request-method",
            HeaderValue::from_static("POST"),
        );
        allowed.headers_mut().insert(
            "access-control-request-headers",
            HeaderValue::from_static("authorization, content-type"),
        );
        allowed.headers_mut().insert(
            "access-control-request-private-network",
            HeaderValue::from_static("true"),
        );
        let response = security.preflight(&allowed);
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert_eq!(
            response.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN],
            "http://127.0.0.1:4141"
        );
        assert_eq!(
            response.headers()["access-control-allow-private-network"],
            "true"
        );

        let mut public = allowed;
        public.headers_mut().insert(
            header::ORIGIN,
            HeaderValue::from_static("https://attacker.example"),
        );
        public
            .headers_mut()
            .insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
        let response = security.preflight(&public);
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(
            !response
                .headers()
                .contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN)
        );
        assert!(
            !response
                .headers()
                .contains_key("access-control-allow-private-network")
        );
    }

    #[test]
    fn credentials_and_forwarding_claims_never_go_upstream() {
        for name in [
            "authorization",
            "x-api-key",
            "x-anastro-proxy-token",
            "cookie",
            "origin",
            "sec-fetch-site",
            "forwarded",
            "x-forwarded-for",
            "x-forwarded-host",
            "x-real-ip",
            "anastro-org",
        ] {
            assert!(
                dropped_request_header(&HeaderName::from_bytes(name.as_bytes()).unwrap()),
                "{name}"
            );
        }
        assert!(!dropped_request_header(&header::CONTENT_TYPE));
        assert!(!dropped_request_header(&HeaderName::from_static(
            "anthropic-version"
        )));
    }

    #[tokio::test]
    async fn streaming_cancellation_releases_the_concurrency_slot() {
        let semaphore = Arc::new(Semaphore::new(1));
        let permit = semaphore.clone().try_acquire_owned().unwrap();
        let body = PermitBody {
            inner: Box::pin(Full::new(Bytes::from_static(b"event: message\n\n"))),
            _permit: permit,
        };
        assert!(semaphore.clone().try_acquire_owned().is_err());
        drop(body);
        assert!(semaphore.clone().try_acquire_owned().is_ok());
    }

    #[tokio::test]
    async fn accepted_http_requests_stream_and_strip_untrusted_identity() {
        let hits = Arc::new(AtomicUsize::new(0));
        let (client, _local, _upstream) = upstream(hits.clone()).await;
        let proxy = InferenceProxy::new(client, Some("trusted-org".into()), security());

        let mut req = browser_request(
            HttpMethod::POST,
            "/v1/inference/responses",
            "http://127.0.0.1:4141",
            "same-origin",
            "cors",
            "empty",
        );
        *req.body_mut() = Full::new(Bytes::from_static(br#"{"model":"test"}"#));
        let headers = req.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        headers.insert(header::COOKIE, HeaderValue::from_static("stolen=x"));
        headers.insert("forwarded", HeaderValue::from_static("for=attacker"));
        headers.insert("x-forwarded-for", HeaderValue::from_static("203.0.113.1"));
        headers.insert("anastro-org", HeaderValue::from_static("attacker-org"));

        let response = proxy.handle(req).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN],
            "http://127.0.0.1:4141"
        );
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let seen: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(seen["authorization"], false);
        assert_eq!(seen["api_key"], false);
        assert_eq!(seen["cookie"], false);
        assert_eq!(seen["origin"], false);
        assert_eq!(seen["forwarded"], false);
        assert_eq!(seen["org"], "trusted-org");
        assert_eq!(seen["body"], r#"{"model":"test"}"#);
        assert!(!String::from_utf8_lossy(&body).contains(TOKEN));
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Public no-cors traffic is rejected before it opens an upstream
        // stream, even if a captured token is replayed.
        let public = browser_request(
            HttpMethod::POST,
            "/v1/inference/responses",
            "https://attacker.example",
            "cross-site",
            "no-cors",
            "empty",
        );
        assert_eq!(proxy.handle(public).await.status(), StatusCode::FORBIDDEN);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        let mut missing = request(HttpMethod::POST, "/v1/inference/responses");
        missing.headers_mut().remove(header::AUTHORIZATION);
        missing.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        assert_eq!(
            proxy.handle(missing).await.status(),
            StatusCode::UNAUTHORIZED
        );

        let mut form = request(HttpMethod::POST, "/v1/inference/responses");
        form.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/x-www-form-urlencoded"),
        );
        assert_eq!(
            proxy.handle(form).await.status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE
        );

        let mut oversized = request(HttpMethod::POST, "/v1/inference/responses");
        oversized.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        oversized.headers_mut().insert(
            header::CONTENT_LENGTH,
            HeaderValue::from_str(&(MAX_REQUEST + 1).to_string()).unwrap(),
        );
        assert_eq!(
            proxy.handle(oversized).await.status(),
            StatusCode::PAYLOAD_TOO_LARGE
        );

        let mut forged = request(HttpMethod::POST, "/v1/inference/responses");
        forged
            .headers_mut()
            .insert(header::HOST, HeaderValue::from_static("attacker.example"));
        forged.headers_mut().insert(
            "x-forwarded-host",
            HeaderValue::from_static("127.0.0.1:4141"),
        );
        assert_eq!(proxy.handle(forged).await.status(), StatusCode::FORBIDDEN);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn credential_file_is_private_and_removed() {
        use std::os::unix::fs::PermissionsExt as _;

        let path = std::env::temp_dir().join(format!(
            "anastroctl-inference-test-{}-{}.token",
            std::process::id(),
            random_credential().unwrap()
        ));
        {
            let file = CredentialFile::create(Some(path.clone()), TOKEN).unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), format!("{TOKEN}\n"));
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            drop(file);
        }
        assert!(!path.exists());
    }
}
