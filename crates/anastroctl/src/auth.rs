//! Signing in a device, and managing your devices and web sessions (§18.3).

use std::path::Path;
use std::time::Duration;

use anastro_api_types::sessions::{
    ApiToken, ApprovedWebLogin, Invite, OidcIdentity, OperatorRecovery, OperatorRecoveryLink,
    Passkey, RECOVERY_CONTEXT, RecoveryClaims, RecoveryLink, WebSession,
};
use anastro_api_types::{
    Device, DeviceLogin, DeviceLoginState, DeviceLoginStatus, EnrolledDevice, NodeInfo,
    StartDeviceLogin, WhoAmI,
};
use anastro_iroh_transport::{EndpointId, Method, SecretKey};
use anyhow::{Context as _, bail};
use serde_json::json;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::remote::{self, Session};
use anastroctl_lib::{device, phone};

const POLL: Duration = Duration::from_secs(2);
const ADMIT_WAIT: Duration = Duration::from_secs(20);

/// Ask the cluster to approve this device, then wait until someone does.
///
/// The request goes over the HTTPS API, because the device isn't enrolled yet and
/// so can't reach any node over iroh. Plain HTTP is refused except to this
/// machine: on an untrusted network someone could answer with their own login
/// code and get their key approved as yours.
pub async fn login(
    client_file: &Path,
    context: Option<&str>,
    name: Option<String>,
) -> anyhow::Result<()> {
    let ctx = remote::load_context(client_file, context)?;
    let (api, http) = https_api(ctx.https_api.as_deref(), "login")?;
    let api = api.as_str();
    let id = remote::device_key(client_file)?.public();
    let name = name.unwrap_or_else(hostname);

    let resp = http
        .post(format!("{api}/v1/auth/device-logins"))
        .json(&StartDeviceLogin {
            endpoint_id: id.to_string(),
            name: name.clone(),
            info: device::info(&format!("anastroctl {}", env!("CARGO_PKG_VERSION"))),
        })
        .send()
        .await
        .with_context(|| format!("reaching {api}"))?;
    let login: DeviceLogin = checked(resp).await?.json().await?;

    println!(
        "To approve this device, run on a device that's already signed in:\n\n    anastroctl account device approve {}\n\n\
         It will show up as {name:?} ({}). Waiting for approval (expires {})...",
        login.code,
        id.fmt_short(),
        login.expires_at.format(&Rfc3339)?,
    );
    loop {
        tokio::time::sleep(POLL).await;
        let resp = http
            .get(format!("{api}/v1/auth/device-logins/{}", login.id))
            .send()
            .await;
        let state: DeviceLoginState = match resp {
            Ok(resp) => checked(resp).await?.json().await?,
            Err(e) => {
                eprintln!("still waiting ({e})");
                continue;
            }
        };
        match state.status {
            DeviceLoginStatus::Pending => {}
            DeviceLoginStatus::Approved => {
                if ctx.nodes.is_empty() || admitted(client_file, context).await {
                    println!("Approved. This device is signed in.");
                } else {
                    println!(
                        "Approved. The nodes haven't admitted this device yet; try again in a few seconds."
                    );
                }
                return Ok(());
            }
            DeviceLoginStatus::Expired => bail!("the login expired; run `anastroctl login` again"),
        }
    }
}

/// The context's HTTPS API, and a client for it. Plain HTTP is refused but
/// to this machine: whoever answers chooses what we're told.
fn https_api(api: Option<&str>, what: &str) -> anyhow::Result<(String, reqwest::Client)> {
    let api = api.with_context(|| {
        format!("this context has no https_api; {what} goes through the cluster's HTTPS API")
    })?;
    let api = api.trim_end_matches('/');
    let url = reqwest::Url::parse(api).with_context(|| format!("https_api {api:?}"))?;
    let loopback = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if url.scheme() != "https" && !loopback {
        bail!("https_api must be https:// (plain http is only allowed to localhost)");
    }
    let _ = rustls::crypto::ring::default_provider().install_default();
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()?;
    Ok((api.to_owned(), http))
}

/// A recovery link for a cluster admin (the first, by default) who has lost
/// every passkey and device, from the operator bundle (§18.3): a request
/// signed with its `auth/recovery_key`, over the HTTPS API, so it works from
/// any machine with the bundle and an identity that decrypts it.
pub async fn operator_recover(
    client_file: &Path,
    context: Option<&str>,
    key: &anastro_iroh_transport::SecretKey,
    user: Option<&str>,
) -> anyhow::Result<()> {
    let ctx = remote::load_context(client_file, context)?;
    let (api, http) = https_api(ctx.https_api.as_deref(), "recovery")?;
    let claims = serde_json::to_vec(&RecoveryClaims {
        user: user.map(str::to_owned),
        nonce: uuid::Uuid::new_v4(),
        issued_at: OffsetDateTime::now_utc().unix_timestamp(),
    })?;
    let signature = key.sign(&[RECOVERY_CONTEXT, &claims].concat());
    let b64 = |b: &[u8]| data_encoding::BASE64URL_NOPAD.encode(b);
    let resp = http
        .post(format!("{api}/v1/auth/recovery"))
        .json(&OperatorRecovery {
            claims: b64(&claims),
            signature: b64(&signature.to_bytes()),
        })
        .send()
        .await
        .with_context(|| format!("reaching {api}"))?;
    let link: OperatorRecoveryLink = checked(resp).await?.json().await?;
    eprintln!("a recovery link for {}:", link.user);
    print_link(&link.link, link.url.as_deref(), link.expires_at)
}

/// Whose API tokens: yours, or a service account's in the current org.
pub struct TokenOwner<'a> {
    pub org: Option<&'a str>,
    pub service_account: Option<&'a str>,
    /// The service account's project, if it belongs to one.
    pub project: Option<&'a str>,
}

impl TokenOwner<'_> {
    async fn path(&self, session: &Session) -> anyhow::Result<String> {
        Ok(match self.service_account {
            None => "/v1/auth/tokens".into(),
            Some(name) => {
                let org = crate::orgs::org(session, self.org).await?;
                let sa = crate::orgs::service_account(session, &org, self.project, name).await?;
                format!("/v1/service-accounts/{}/api-tokens", sa.id)
            }
        })
    }
}

/// Make an API token (§18.2): printed once.
pub async fn create_token(
    session: &Session,
    owner: TokenOwner<'_>,
    name: Option<&str>,
    projects: &[String],
    scopes: &[String],
    ttl: &str,
) -> anyhow::Result<()> {
    let ttl = humantime::parse_duration(ttl).with_context(|| format!("bad ttl {ttl:?}"))?;
    let projects = if projects.is_empty() {
        None
    } else {
        let org = crate::orgs::org(session, owner.org).await?;
        let mut ids = Vec::new();
        for p in projects {
            ids.push(crate::orgs::project(session, &org, p).await?.id);
        }
        Some(ids)
    };
    let path = owner.path(session).await?;
    let token: ApiToken = session
        .call(
            None,
            Method::POST,
            &path,
            Some(&json!({
                "name": name,
                "ttl_seconds": ttl.as_secs(),
                "projects": projects,
                "scopes": (!scopes.is_empty()).then_some(scopes),
            })),
        )
        .await?;
    println!("{}", token.token.as_deref().unwrap_or_default());
    eprintln!(
        "{} ({}), until {}; shown once: use it as `Authorization: Bearer <token>`",
        token.name,
        token.id,
        token.expires_at.format(&Rfc3339)?
    );
    Ok(())
}

pub async fn list_tokens(session: &Session, owner: TokenOwner<'_>) -> anyhow::Result<()> {
    let path = owner.path(session).await?;
    let tokens: Vec<ApiToken> = session.call(None, Method::GET, &path, None).await?;
    println!(
        "{:<36} {:<20} {:<20} {:<26} {:<20} SCOPES",
        "ID", "NAME", "PREFIX", "EXPIRES", "PROJECTS"
    );
    for t in tokens {
        let projects = t.projects.map_or_else(
            || "any".to_owned(),
            |ps| {
                ps.iter()
                    .map(|p| p.to_string()[..8].to_owned())
                    .collect::<Vec<_>>()
                    .join(",")
            },
        );
        let scopes = if t.scopes.is_empty() {
            "all".to_owned()
        } else {
            t.scopes.join(",")
        };
        println!(
            "{:<36} {:<20} {:<20} {:<26} {:<20} {scopes}",
            t.id,
            t.name,
            t.prefix,
            t.expires_at.format(&Rfc3339)?,
            projects
        );
    }
    Ok(())
}

pub async fn revoke_token(
    session: &Session,
    owner: TokenOwner<'_>,
    id: &str,
) -> anyhow::Result<()> {
    let path = owner.path(session).await?;
    let _: () = session
        .call(None, Method::DELETE, &format!("{path}/{id}"), None)
        .await?;
    println!("revoked {id}");
    Ok(())
}

/// Wait until a node admits this device: an approval reaches each node's
/// endpoint a poll or two after Postgres (§11.4), and a script that runs the
/// next command at once shouldn't be turned away.
async fn admitted(client_file: &Path, context: Option<&str>) -> bool {
    let Ok(session) = Session::open(client_file, context, remote::As::Device).await else {
        return false;
    };
    let deadline = tokio::time::Instant::now() + ADMIT_WAIT;
    let ok = loop {
        let me = session
            .call::<WhoAmI>(None, Method::GET, "/v1/auth/whoami", None)
            .await;
        if matches!(me, Ok(WhoAmI::User { .. })) {
            break true;
        }
        if tokio::time::Instant::now() >= deadline {
            break false;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    session.close().await;
    ok
}

async fn checked(resp: reqwest::Response) -> anyhow::Result<reqwest::Response> {
    if resp.status().is_success() {
        return Ok(resp);
    }
    let status = resp.status().as_u16();
    let body = resp.bytes().await.unwrap_or_default();
    bail!("{}", remote::problem(status, &body))
}

fn hostname() -> String {
    std::process::Command::new("hostname")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "anastroctl".into())
}

pub async fn whoami(session: &Session) -> anyhow::Result<()> {
    let me: WhoAmI = session
        .call(None, Method::GET, "/v1/auth/whoami", None)
        .await?;
    match me {
        WhoAmI::Anonymous => {
            println!("anonymous (this device isn't enrolled; run `anastroctl login`)")
        }
        WhoAmI::User {
            name,
            cluster_role,
            device,
            ..
        } => println!(
            "{name}{} on device {}",
            cluster_role.map(|r| format!(" ({r})")).unwrap_or_default(),
            short(&device)
        ),
        WhoAmI::ServiceAccount { name, role, .. } => {
            println!("service account {name} ({role})")
        }
        WhoAmI::Node { name } => println!("node {name}"),
        WhoAmI::Thread { id, acting_as, .. } => println!("thread {id}, acting as {acting_as}"),
    }
    Ok(())
}

pub async fn list_devices(session: &Session) -> anyhow::Result<()> {
    let devices: Vec<Device> = session
        .call(None, Method::GET, "/v1/auth/devices", None)
        .await?;
    let now = OffsetDateTime::now_utc();
    println!(
        "{:<24} {:<12} {:<22} {:<32} DEVICE",
        "NAME", "ENDPOINT", "APPROVED", "STATE"
    );
    for d in devices {
        let state = if d.revoked_at.is_some() {
            "revoked".to_owned()
        } else if d.expires_at.is_some_and(|e| e <= now) {
            "expired".to_owned()
        } else if let Some(e) = d.expires_at {
            format!("active until {}", e.format(&Rfc3339)?)
        } else {
            "active".to_owned()
        };
        let name = if d.current {
            format!("{} *", d.name)
        } else {
            d.name
        };
        println!(
            "{:<24} {:<12} {:<22} {state:<32} {}",
            name,
            short(&d.endpoint_id),
            d.approved_at.format(&Rfc3339)?,
            device::describe(&d.info),
        );
    }
    Ok(())
}

pub async fn approve(
    session: &Session,
    code: &str,
    expires_in_days: Option<u16>,
) -> anyhow::Result<()> {
    let body = json!({ "code": code, "expires_in_days": expires_in_days });
    let device: Device = session
        .call(
            None,
            Method::POST,
            "/v1/auth/device-logins/approve",
            Some(&body),
        )
        .await?;
    let about = device::describe(&device.info);
    let about = if about.is_empty() {
        String::new()
    } else {
        format!(", {about}")
    };
    println!(
        "approved {:?} ({}{about}). If that isn't the device you expected, revoke it: anastroctl account device revoke {}",
        device.name,
        short(&device.endpoint_id),
        short(&device.endpoint_id)
    );
    Ok(())
}

/// Enroll another device's public key over this device's signed-in connection.
pub async fn enroll(
    session: &Session,
    endpoint_id: anastro_iroh_transport::EndpointId,
    name: &str,
    expires_in_days: Option<u16>,
) -> anyhow::Result<()> {
    let enrolled: EnrolledDevice = session
        .call(
            None,
            Method::POST,
            "/v1/auth/devices",
            Some(&json!({
                "endpoint_id": endpoint_id.to_string(),
                "name": name,
                "expires_in_days": expires_in_days,
                "pairing": false,
            })),
        )
        .await?;
    println!(
        "enrolled {:?} ({})",
        enrolled.device.name, enrolled.device.endpoint_id
    );
    Ok(())
}

/// A code a phone scans to connect as one of your devices (§15.7): a pairing
/// key enrolled for ten minutes, and the nodes as this client reaches them.
/// Then wait for the phone to swap in its own key, unless `link_only`.
pub async fn connect_phone(
    session: &Session,
    context: &str,
    name: &str,
    link_only: bool,
) -> anyhow::Result<()> {
    let key = SecretKey::generate();
    let pairing = key.public().to_string();
    let body = json!({ "endpoint_id": pairing, "name": name, "pairing": true });
    let enrolled: EnrolledDevice = session
        .call(None, Method::POST, "/v1/auth/devices", Some(&body))
        .await?;
    let nodes = phone_nodes(&session.context().nodes, &enrolled.nodes);
    if !nodes
        .iter()
        .any(|n| n.relay.is_some() || !n.addrs.is_empty())
    {
        bail!(
            "neither this context nor the cluster names a relay or address for a phone to reach a node by"
        );
    }
    let link = phone::Payload::new(&key, context, nodes).link();
    if link_only {
        println!("{link}");
        return Ok(());
    }
    print_qr(&link)?;
    println!(
        "Scan this with the phone's Camera, or with Scan code in the Anastro app.\n\
         It signs the phone in as you, once, within ten minutes. Waiting for the phone (Ctrl-C to stop)…"
    );
    loop {
        tokio::time::sleep(POLL).await;
        let devices: Vec<Device> = session
            .call(None, Method::GET, "/v1/auth/devices", None)
            .await?;
        let Some(code) = devices.iter().find(|d| d.endpoint_id == pairing) else {
            bail!("the pairing key is gone; run this again");
        };
        if code.revoked_at.is_some() {
            // `replace` enrolls the phone's key by the pairing key's name, then
            // revokes the pairing key, in one transaction.
            let phone = devices.iter().find(|d| {
                d.name == code.name
                    && d.revoked_at.is_none()
                    && d.endpoint_id != pairing
                    && d.approved_at >= code.approved_at
            });
            match phone {
                Some(d) => println!("connected {:?} ({})", d.name, short(&d.endpoint_id)),
                None => println!("the code was revoked before a phone used it"),
            }
            return Ok(());
        }
        if code
            .expires_at
            .is_some_and(|e| e <= OffsetDateTime::now_utc())
        {
            bail!("the code expired unused; run this again for a new one");
        }
    }
}

/// The cluster's control-plane nodes, the ones that answer a device, as this
/// client reaches them: its relays and direct addresses where it has them.
/// Workers in the client file answer only an operator, so they're left out.
fn phone_nodes(
    ours: &[remote::NodeRef],
    cluster: &[anastro_api_types::ClientNode],
) -> Vec<phone::Node> {
    if cluster.is_empty() {
        return ours.iter().map(phone::Node::from).collect();
    }
    cluster
        .iter()
        .map(|c| {
            let mut node = ours
                .iter()
                .find(|n| n.node_id.to_string() == c.node_id)
                .map(phone::Node::from)
                .unwrap_or_else(|| phone::Node {
                    name: c.name.clone(),
                    node_id: c.node_id.clone(),
                    relay: None,
                    addrs: Vec::new(),
                });
            if node.relay.is_none() {
                node.relay.clone_from(&c.relay);
            }
            node
        })
        .collect()
}

/// `text` as a QR code, dark on light whatever the terminal's colors: a
/// phone reads an inverted code poorly.
fn print_qr(text: &str) -> anyhow::Result<()> {
    use qrcode::render::unicode::Dense1x2;
    use std::io::IsTerminal as _;
    let qr = qrcode::QrCode::with_error_correction_level(text, qrcode::EcLevel::L)
        .context("making the QR code")?;
    let tty = std::io::stdout().is_terminal();
    let art = qr
        .render::<Dense1x2>()
        .dark_color(Dense1x2::Dark)
        .light_color(Dense1x2::Light)
        .quiet_zone(!tty)
        .build();
    let width = art.lines().next().map_or(0, |l| l.chars().count()) + 4;
    if tty
        && let Ok(w) = rustix::termios::tcgetwinsize(std::io::stdout())
        && w.ws_col > 0
        && usize::from(w.ws_col) < width
    {
        bail!(
            "the code is {width} columns wide and the terminal {}: widen it, or pass --link for the link instead",
            w.ws_col
        );
    }
    if !tty {
        println!("{art}");
        return Ok(());
    }
    // Black on white, with a margin of two blocks.
    let blank = " ".repeat(width);
    println!("\x1b[30;107m{blank}\x1b[0m");
    for line in art.lines() {
        println!("\x1b[30;107m  {line}  \x1b[0m");
    }
    println!("\x1b[30;107m{blank}\x1b[0m");
    Ok(())
}

/// Revoke a device by name or endpoint ID prefix.
pub async fn revoke(session: &Session, which: &str) -> anyhow::Result<()> {
    let devices: Vec<Device> = session
        .call(None, Method::GET, "/v1/auth/devices", None)
        .await?;
    let matches: Vec<&Device> = devices
        .iter()
        .filter(|d| d.revoked_at.is_none())
        .filter(|d| d.name == which || d.endpoint_id.starts_with(which))
        .collect();
    let device = match matches.as_slice() {
        [d] => d,
        [] => bail!("no active device named or starting with {which:?}"),
        _ => bail!(
            "{which:?} matches {} devices; use more of the endpoint ID",
            matches.len()
        ),
    };
    let _: () = session
        .call(
            None,
            Method::DELETE,
            &format!("/v1/auth/devices/{}", device.endpoint_id),
            None,
        )
        .await?;
    println!("revoked {:?} ({})", device.name, short(&device.endpoint_id));
    Ok(())
}

/// Sign in the browser showing `code` as you (§18.2).
pub async fn approve_session(session: &Session, code: &str) -> anyhow::Result<()> {
    let approved: ApprovedWebLogin = session
        .call(
            None,
            Method::POST,
            "/v1/auth/web-logins/approve",
            Some(&json!({ "code": code })),
        )
        .await?;
    println!(
        "signed in {:?}. If that isn't the browser you expected: anastroctl account session list, then revoke it",
        approved.name
    );
    Ok(())
}

pub async fn list_sessions(session: &Session) -> anyhow::Result<()> {
    let sessions: Vec<WebSession> = session
        .call(None, Method::GET, "/v1/auth/sessions", None)
        .await?;
    println!(
        "{:<36} {:<24} {:<12} {:<22} LAST SEEN",
        "ID", "NAME", "BY", "SIGNED IN"
    );
    for s in sessions {
        println!(
            "{:<36} {:<24} {:<12} {:<22} {}",
            s.id,
            s.name,
            s.auth_method,
            s.created_at.format(&Rfc3339)?,
            s.last_seen_at.format(&Rfc3339)?
        );
    }
    Ok(())
}

pub async fn revoke_session(session: &Session, id: &str) -> anyhow::Result<()> {
    let _: () = session
        .call(
            None,
            Method::DELETE,
            &format!("/v1/auth/sessions/{id}"),
            None,
        )
        .await?;
    println!("signed out {id}");
    Ok(())
}

/// Your passkeys (§18.2). They're registered in the web UI, which a device
/// opens signed in with `anastroctl ui`.
pub async fn list_passkeys(session: &Session) -> anyhow::Result<()> {
    let passkeys: Vec<Passkey> = session
        .call(None, Method::GET, "/v1/auth/passkeys", None)
        .await?;
    if passkeys.is_empty() {
        println!("no passkeys: add one in the web UI, under Settings → Passkeys");
        return Ok(());
    }
    println!(
        "{:<36} {:<24} {:<28} {:<22} LAST USED",
        "ID", "NAME", "AT", "ADDED"
    );
    for p in passkeys {
        println!(
            "{:<36} {:<24} {:<28} {:<22} {}",
            p.id,
            p.name,
            p.rp_id,
            p.created_at.format(&Rfc3339)?,
            p.last_used_at
                .map(|t| t.format(&Rfc3339))
                .transpose()?
                .unwrap_or_else(|| "never".into())
        );
    }
    Ok(())
}

pub async fn rename_passkey(session: &Session, id: &str, name: &str) -> anyhow::Result<()> {
    let _: () = session
        .call(
            None,
            Method::PATCH,
            &format!("/v1/auth/passkeys/{id}"),
            Some(&json!({ "name": name })),
        )
        .await?;
    println!("renamed {id} to {name:?}");
    Ok(())
}

pub async fn remove_passkey(session: &Session, id: &str) -> anyhow::Result<()> {
    let _: () = session
        .call(
            None,
            Method::DELETE,
            &format!("/v1/auth/passkeys/{id}"),
            None,
        )
        .await?;
    println!("removed passkey {id}");
    Ok(())
}

/// The OIDC identities that sign you in (§18.2).
pub async fn list_identities(session: &Session) -> anyhow::Result<()> {
    let ids: Vec<OidcIdentity> = session
        .call(None, Method::GET, "/v1/auth/identities", None)
        .await?;
    println!("{:<36} {:<12} {:<32} EMAIL", "ID", "PROVIDER", "SUBJECT");
    for i in ids {
        println!(
            "{:<36} {:<12} {:<32} {}",
            i.id,
            i.provider,
            i.subject,
            i.email.as_deref().unwrap_or("-")
        );
    }
    Ok(())
}

pub async fn unlink_identity(session: &Session, id: &str) -> anyhow::Result<()> {
    let _: () = session
        .call(
            None,
            Method::DELETE,
            &format!("/v1/auth/identities/{id}"),
            None,
        )
        .await?;
    println!("unlinked {id}");
    Ok(())
}

/// How to hand someone a link: the full URL with a UI hostname, else the
/// path on the UI.
fn print_link(link: &str, url: Option<&str>, expires_at: OffsetDateTime) -> anyhow::Result<()> {
    match url {
        Some(url) => println!("{url}"),
        None => println!("{link}  (on the web UI: no [api] ui_hostname is set)"),
    }
    eprintln!(
        "single-use, until {}; send it privately: whoever opens it gets the account",
        expires_at.format(&Rfc3339)?
    );
    Ok(())
}

/// Invite someone to the current org (§18.3).
pub async fn invite(
    session: &Session,
    org_flag: Option<&str>,
    email: &str,
    role: Option<&str>,
    project: Option<&str>,
    project_role: Option<&str>,
) -> anyhow::Result<()> {
    let org = crate::orgs::org(session, org_flag).await?;
    let invite: Invite = session
        .call(
            None,
            Method::POST,
            &format!("/v1/orgs/{}/invites", org.id),
            Some(&json!({ "email": email, "role": role, "project": project, "project_role": project_role })),
        )
        .await?;
    eprintln!(
        "invited {} to {} as {}",
        invite.email, org.name, invite.role
    );
    print_link(
        invite.link.as_deref().unwrap_or_default(),
        invite.url.as_deref(),
        invite.expires_at,
    )
}

pub async fn list_invites(session: &Session, org_flag: Option<&str>) -> anyhow::Result<()> {
    let org = crate::orgs::org(session, org_flag).await?;
    let invites: Vec<Invite> = session
        .call(
            None,
            Method::GET,
            &format!("/v1/orgs/{}/invites", org.id),
            None,
        )
        .await?;
    println!("{:<36} {:<32} {:<8} EXPIRES", "ID", "EMAIL", "ROLE");
    for i in invites {
        println!(
            "{:<36} {:<32} {:<8} {}",
            i.id,
            i.email,
            i.role,
            i.expires_at.format(&Rfc3339)?
        );
    }
    Ok(())
}

pub async fn revoke_invite(
    session: &Session,
    org_flag: Option<&str>,
    id: &str,
) -> anyhow::Result<()> {
    let org = crate::orgs::org(session, org_flag).await?;
    let _: () = session
        .call(
            None,
            Method::DELETE,
            &format!("/v1/orgs/{}/invites/{id}", org.id),
            None,
        )
        .await?;
    println!("withdrew invite {id}");
    Ok(())
}

/// A recovery link for a user who lost every passkey and device (§18.3).
pub async fn recover(session: &Session, user: &str) -> anyhow::Result<()> {
    let link: RecoveryLink = session
        .call(
            None,
            Method::POST,
            &format!("/v1/users/{user}/recovery-links"),
            None,
        )
        .await?;
    print_link(&link.link, link.url.as_deref(), link.expires_at)
}

pub async fn nodes(session: &Session) -> anyhow::Result<()> {
    let nodes: Vec<NodeInfo> = session
        .call(None, Method::GET, "/v1/cluster/nodes", None)
        .await?;
    println!("{:<12} {:<66} REGISTERED", "NAME", "ENDPOINT");
    for n in nodes {
        println!(
            "{:<12} {:<66} {}",
            n.name,
            n.endpoint_id,
            n.registered_at.format(&Rfc3339)?
        );
    }
    Ok(())
}

fn short(endpoint_id: &str) -> String {
    endpoint_id
        .parse::<EndpointId>()
        .map(|id| id.fmt_short().to_string())
        .unwrap_or_else(|_| endpoint_id.chars().take(10).collect())
}
