//! Signing in a device, and managing your devices, invites and recovery (§18.3).

use std::path::Path;
use std::time::Duration;

use anastro_api_types::credentials::{
    ApiKey, Invite, OperatorRecovered, OperatorRecovery, RECOVERY_CONTEXT, RecoveryClaims,
    RecoveryDevice, RecoveryLink,
};
use anastro_api_types::{ClientNode, Device, EnrolledDevice, NodeInfo, WhoAmI};
use anastro_iroh_transport::{EndpointId, Method, SecretKey};
use anyhow::{Context as _, bail};
use serde_json::json;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::remote::{self, Session};
use anastroctl_lib::{device, enroll, phone};

const POLL: Duration = Duration::from_secs(2);
const ADMIT_WAIT: Duration = Duration::from_secs(20);

/// What `anastroctl login` prints for an approver: this device's key, and
/// the name it suggests, e.g. `anastro-device:<endpoint ID>?name=laptop`.
pub const JOIN_PREFIX: &str = "anastro-device:";

/// A device's join string, or its bare endpoint ID: the key and its name.
pub fn parse_join(input: &str) -> anyhow::Result<(EndpointId, Option<String>)> {
    let input = input.trim();
    let rest = input.strip_prefix(JOIN_PREFIX).unwrap_or(input);
    let (id, query) = rest.split_once('?').unwrap_or((rest, ""));
    let id: EndpointId = id
        .parse()
        .context("that isn't a device's join string (anastro-device:…) or endpoint ID")?;
    let name = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("name="))
        .and_then(unescape)
        .filter(|v| !v.trim().is_empty());
    Ok((id, name))
}

pub fn join_string(id: &EndpointId, name: &str) -> String {
    let name: String = name
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect();
    format!("{JOIN_PREFIX}{id}?name={name}")
}

/// `%XX` escapes undone; None if one is malformed or the result isn't UTF-8.
fn unescape(s: &str) -> Option<String> {
    let mut out = Vec::with_capacity(s.len());
    let mut bytes = s.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let hex = [bytes.next()?, bytes.next()?];
            out.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
        } else {
            out.push(b);
        }
    }
    String::from_utf8(out).ok()
}

/// Sign this device in (§18.3). With a link (an invite, a recovery link or a
/// pairing code), redeem it and add its cluster to the client file. Without
/// one, print this device's join string for someone signed in to approve,
/// and wait until the nodes admit it: nothing here reaches the cluster
/// before then, so there's nothing to intercept.
pub async fn login(
    client_file: &Path,
    context: Option<&str>,
    name: Option<String>,
    link: Option<&str>,
    user_name: Option<&str>,
) -> anyhow::Result<()> {
    let name = name.unwrap_or_else(hostname);
    let own = remote::device_key(client_file)?;
    let info = device::info(&format!("anastroctl {}", env!("CARGO_PKG_VERSION")));
    if let Some(link) = link {
        let payload = enroll::parse(link)?;
        let session = Session::reach(enroll::nodes(&payload)?, payload.key()?).await?;
        let result = async {
            let who = enroll::identify(&session).await?;
            if let WhoAmI::Enrollment {
                purpose,
                email,
                org,
                role,
                user_name: recovering,
                ..
            } = &who
            {
                match purpose.as_str() {
                    "invite" => eprintln!(
                        "accepting the invite for {} to {} as {}",
                        email.as_deref().unwrap_or("you"),
                        org.as_deref().unwrap_or("the cluster"),
                        role.as_deref().unwrap_or("a member")
                    ),
                    _ => eprintln!(
                        "recovering {}",
                        recovering.as_deref().unwrap_or("your account")
                    ),
                }
            }
            enroll::sign_in(&session, &who, &own, &name, &info, user_name).await
        }
        .await;
        session.close().await;
        let signed = result?;
        let context = enroll::add_context(client_file, &payload.context, &payload.nodes)?;
        anastroctl_lib::wellknown::pin(
            client_file,
            &context,
            &payload.operator_keys,
            payload.hooks.as_deref(),
        )?;
        let session = Session::open(client_file, Some(&context), remote::As::Device).await?;
        let admitted = enroll::admitted(&session, &signed.user).await;
        session.close().await;
        admitted?;
        println!(
            "Signed in as this device ({}), in context {context:?}.",
            own.public().fmt_short()
        );
        return Ok(());
    }

    let join = join_string(&own.public(), &name);
    let has_nodes = remote::load_context(client_file, context).is_ok_and(|c| !c.nodes.is_empty());
    if !has_nodes {
        println!("{join}");
        bail!(
            "this client file names no cluster yet. On a signed-in device, run \
             `anastroctl account device link` and pass its link to `anastroctl login --enroll <link>`; \
             or add the cluster's nodes to {} and approve the line above",
            client_file.display()
        );
    }
    println!(
        "To approve this device, run on a device that's already signed in:\n\n    \
         anastroctl account device approve '{join}'\n\n\
         or paste it in Settings → Devices → Approve. It shows up as {name:?} ({}). \
         Waiting (Ctrl-C to stop)…",
        own.public().fmt_short()
    );
    let session = Session::open(client_file, context, remote::As::Device).await?;
    let deadline = tokio::time::Instant::now() + LOGIN_WAIT;
    let result = loop {
        match session
            .call::<WhoAmI>(None, Method::GET, "/v1/auth/whoami", None)
            .await
        {
            Ok(WhoAmI::User { name, .. }) => break Ok(name),
            _ if tokio::time::Instant::now() >= deadline => {
                break Err(anyhow::anyhow!(
                    "nobody approved this device within {} minutes; run `anastroctl login` again",
                    LOGIN_WAIT.as_secs() / 60
                ));
            }
            _ => tokio::time::sleep(POLL).await,
        }
    };
    if result.is_ok() {
        let _: anyhow::Result<serde_json::Value> = session
            .call(
                None,
                Method::PUT,
                "/v1/auth/devices/info",
                Some(&json!(info)),
            )
            .await;
    }
    session.close().await;
    println!("Approved: this device is signed in as {}.", result?);
    Ok(())
}

/// `anastroctl login <hooks hostname>` (§11.5): add the cluster a tunnel's
/// hooks hostname describes to the client file, from its signed well-known
/// document. That hostname's TLS ends at Cloudflare, so the document is
/// trusted only for an operator key the caller names (`--operator-key`, the
/// whole key or at least its first 16 hex digits), or confirms on a terminal.
/// Returns the context's name.
pub async fn add_by_hostname(
    client_file: &Path,
    context: Option<&str>,
    hooks: &str,
    operator_key: Option<&str>,
) -> anyhow::Result<String> {
    use anastroctl_lib::wellknown;
    let signed = wellknown::fetch(hooks).await?;
    let signer = signed.signer.to_ascii_lowercase();
    match operator_key.map(str::to_ascii_lowercase) {
        Some(k) if k.len() >= 16 && signer.starts_with(&k) => {}
        Some(k) => bail!(
            "{hooks}'s document is signed by {signer}, not the operator key {k} you named; \
             not adding it"
        ),
        None => {
            use std::io::{BufRead as _, IsTerminal as _, Write as _};
            if !std::io::stdin().is_terminal() {
                bail!(
                    "{hooks}'s document is signed by {signer}: pass --operator-key with the \
                     operator key you expect, from the cluster's operator"
                );
            }
            eprint!(
                "{hooks} says it's signed by operator key\n  {signer}\nCheck that with the \
                 cluster's operator. Trust it? [y/N] "
            );
            std::io::stderr().flush()?;
            let mut answer = String::new();
            std::io::stdin().lock().read_line(&mut answer)?;
            if !matches!(answer.trim(), "y" | "Y" | "yes") {
                bail!("not adding {hooks}");
            }
        }
    }
    let doc = wellknown::verify(
        &signed,
        std::slice::from_ref(&signed.signer),
        &Default::default(),
        None,
        None,
    )?;
    anyhow::ensure!(
        doc.operator_keys
            .iter()
            .any(|k| k.eq_ignore_ascii_case(&signed.signer)),
        "{hooks}'s document is signed by a key it doesn't list as an operator key"
    );
    let name = context.map_or_else(|| doc.cluster_name.clone(), str::to_owned);
    wellknown::write_context(client_file, &name, &doc)?;
    eprintln!(
        "added cluster {} ({}) as context {name:?}",
        doc.cluster_name, doc.cluster_id
    );
    Ok(name)
}

/// How long `anastroctl login` waits for an approval.
const LOGIN_WAIT: Duration = Duration::from_secs(15 * 60);

/// Recover a cluster admin (the first, by default) who has lost every device,
/// from the operator bundle (§18.3): a request over iroh from its
/// `auth/recovery_key`, signed with it, that enrolls this device for them. It
/// works from any machine with the bundle, an identity that decrypts it and a
/// client file naming the cluster's nodes.
pub async fn operator_recover(
    client_file: &Path,
    context: Option<&str>,
    key: &anastro_iroh_transport::SecretKey,
    user: Option<&str>,
    name: Option<String>,
) -> anyhow::Result<()> {
    let ctx = remote::load_context(client_file, context)?;
    let own = remote::device_key(client_file)?;
    let claims = serde_json::to_vec(&RecoveryClaims {
        user: user.map(str::to_owned),
        nonce: uuid::Uuid::new_v4(),
        issued_at: OffsetDateTime::now_utc().unix_timestamp(),
        device: RecoveryDevice {
            endpoint_id: own.public().to_string(),
            name: name.unwrap_or_else(hostname),
        },
    })?;
    let message = [RECOVERY_CONTEXT, &claims].concat();
    let signature = key.sign(&message);
    let b64 = |b: &[u8]| data_encoding::BASE64URL_NOPAD.encode(b);
    let session = Session::reach(ctx.nodes, key.clone()).await?;
    let recovered: anyhow::Result<OperatorRecovered> = session
        .call(
            None,
            Method::POST,
            "/v1/auth/recovery",
            Some(&json!(OperatorRecovery {
                claims: b64(&claims),
                signature: b64(&signature.to_bytes()),
                pq: Some(crate::config::pq_sign(key, &message)),
            })),
        )
        .await;
    session.close().await;
    let recovered = recovered?;
    if admitted(client_file, context).await {
        println!(
            "recovered {}: this device ({}) is theirs now",
            recovered.user,
            short(&recovered.device.endpoint_id)
        );
    } else {
        println!(
            "recovered {}: this device ({}) is theirs; the nodes admit it within seconds",
            recovered.user,
            short(&recovered.device.endpoint_id)
        );
    }
    Ok(())
}

/// Whose API keys: yours, or a service account's in the current org.
pub struct KeyOwner<'a> {
    pub org: Option<&'a str>,
    pub service_account: Option<&'a str>,
    /// The service account's project, if it belongs to one.
    pub project: Option<&'a str>,
}

impl KeyOwner<'_> {
    async fn path(&self, session: &Session) -> anyhow::Result<String> {
        Ok(match self.service_account {
            None => "/v1/auth/keys".into(),
            Some(name) => {
                let org = crate::orgs::org(session, self.org).await?;
                let sa = crate::orgs::service_account(session, &org, self.project, name).await?;
                format!("/v1/service-accounts/{}/api-keys", sa.id)
            }
        })
    }
}

/// What `account key create` asked for.
pub struct NewKey<'a> {
    pub name: Option<&'a str>,
    pub projects: &'a [String],
    pub scopes: &'a [String],
    pub ttl: &'a str,
    /// Register this public key instead of making a key pair here.
    pub public_key: Option<&'a str>,
    /// Write the secret here instead of printing it.
    pub out: Option<&'a Path>,
}

/// Make an API key (§18.4): a key pair made here, its public key registered.
/// The secret is printed once (or written to `out`) and never sent.
pub async fn create_key(
    session: &Session,
    owner: KeyOwner<'_>,
    k: NewKey<'_>,
) -> anyhow::Result<()> {
    let ttl = humantime::parse_duration(k.ttl).with_context(|| format!("bad ttl {:?}", k.ttl))?;
    let projects = if k.projects.is_empty() {
        None
    } else {
        let org = crate::orgs::org(session, owner.org).await?;
        let mut ids = Vec::new();
        for p in k.projects {
            ids.push(crate::orgs::project(session, &org, p).await?.id);
        }
        Some(ids)
    };
    let secret = match k.public_key {
        Some(_) => None,
        None => Some(anastro_iroh_transport::SecretKey::generate()),
    };
    let endpoint_id = match (&secret, k.public_key) {
        (Some(key), _) => key.public().to_string(),
        (None, Some(id)) => id.trim().to_owned(),
        (None, None) => unreachable!(),
    };
    if let (Some(key), Some(out)) = (&secret, k.out) {
        write_new_secret(out, &remote::format_api_key(key))?;
    }
    let path = owner.path(session).await?;
    let created: ApiKey = session
        .call(
            None,
            Method::POST,
            &path,
            Some(&json!({
                "name": k.name,
                "endpoint_id": endpoint_id,
                "ttl_seconds": ttl.as_secs(),
                "projects": projects,
                "scopes": (!k.scopes.is_empty()).then_some(k.scopes),
            })),
        )
        .await?;
    match (&secret, k.out) {
        (Some(key), None) => println!("{}", remote::format_api_key(key)),
        (Some(_), Some(out)) => eprintln!("wrote the secret to {}", out.display()),
        (None, _) => {}
    }
    eprintln!(
        "{} ({}), key {}, until {}{}",
        created.name,
        created.id,
        &created.endpoint_id[..10.min(created.endpoint_id.len())],
        created.expires_at.format(&Rfc3339)?,
        if secret.is_some() && k.out.is_none() {
            "; shown once: use it as ANASTRO_KEY, or save it for --key-file"
        } else {
            ""
        }
    );
    Ok(())
}

/// Write `secret` to a file that mustn't exist yet, readable only by us.
fn write_new_secret(path: &Path, secret: &str) -> anyhow::Result<()> {
    use std::io::Write as _;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut f = options
        .open(path)
        .with_context(|| format!("creating {}", path.display()))?;
    writeln!(f, "{secret}")?;
    Ok(())
}

pub async fn list_keys(session: &Session, owner: KeyOwner<'_>) -> anyhow::Result<()> {
    let path = owner.path(session).await?;
    let keys: Vec<ApiKey> = session.call(None, Method::GET, &path, None).await?;
    println!(
        "{:<36} {:<20} {:<12} {:<26} {:<20} SCOPES",
        "ID", "NAME", "KEY", "EXPIRES", "PROJECTS"
    );
    for k in keys {
        let projects = k.projects.map_or_else(
            || "any".to_owned(),
            |ps| {
                ps.iter()
                    .map(|p| p.to_string()[..8].to_owned())
                    .collect::<Vec<_>>()
                    .join(",")
            },
        );
        let scopes = if k.scopes.is_empty() {
            "all".to_owned()
        } else {
            k.scopes.join(",")
        };
        println!(
            "{:<36} {:<20} {:<12} {:<26} {:<20} {scopes}",
            k.id,
            k.name,
            &k.endpoint_id[..10.min(k.endpoint_id.len())],
            k.expires_at.format(&Rfc3339)?,
            projects
        );
    }
    Ok(())
}

pub async fn revoke_key(session: &Session, owner: KeyOwner<'_>, id: &str) -> anyhow::Result<()> {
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
        WhoAmI::Enrollment { purpose, user, .. } => println!("a {purpose} link, for user {user}"),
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

/// Approve a device by its join string (`anastroctl login`'s) or endpoint
/// ID, as one of yours (§18.3). A sensitive action.
pub async fn approve(
    session: &Session,
    join: &str,
    name: Option<&str>,
    expires_in_days: Option<u16>,
) -> anyhow::Result<()> {
    let (endpoint_id, suggested) = parse_join(join)?;
    let name = name
        .map(str::to_owned)
        .or(suggested)
        .unwrap_or_else(|| "device".to_owned());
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
        "approved {:?} ({}). If that isn't the device you expected, revoke it: anastroctl account device revoke {}",
        enrolled.device.name,
        short(&enrolled.device.endpoint_id),
        short(&enrolled.device.endpoint_id)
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
    let link = phone::Payload::new(&key, context, nodes)
        .pinning(session.context())
        .link();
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

/// A link for `key` to the cluster `session` reaches (§18.3): its nodes, as
/// this client reaches them, with the cluster's relays where it has none.
fn link_for(session: &Session, key: &SecretKey, cluster: &[ClientNode]) -> anyhow::Result<String> {
    let nodes = phone_nodes(&session.context().nodes, cluster);
    if !nodes
        .iter()
        .any(|n| n.relay.is_some() || !n.addrs.is_empty())
    {
        bail!("neither this context nor the cluster names a relay or address to reach a node by");
    }
    let name = match session.context().name.as_str() {
        "" => "cluster",
        n => n,
    };
    Ok(phone::Payload::new(key, name, nodes)
        .pinning(session.context())
        .link())
}

fn print_link(link: &str, expires_at: OffsetDateTime) -> anyhow::Result<()> {
    println!("{link}");
    eprintln!(
        "single-use, until {}; send it privately: whoever opens it gets the account. \
         It opens in the Anastro app, or: anastroctl login --enroll '<link>'",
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
    let key = SecretKey::generate();
    let invite: Invite = session
        .call(
            None,
            Method::POST,
            &format!("/v1/orgs/{}/invites", org.id),
            Some(&json!({
                "email": email, "role": role, "project": project, "project_role": project_role,
                "endpoint_id": key.public().to_string(),
            })),
        )
        .await?;
    eprintln!(
        "invited {} to {} as {}",
        invite.email, org.name, invite.role
    );
    print_link(&link_for(session, &key, &invite.nodes)?, invite.expires_at)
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

/// A recovery link for a user who lost every device (§18.3).
pub async fn recover(session: &Session, user: &str) -> anyhow::Result<()> {
    let key = SecretKey::generate();
    let link: RecoveryLink = session
        .call(
            None,
            Method::POST,
            &format!("/v1/users/{user}/recovery-links"),
            Some(&json!({ "endpoint_id": key.public().to_string() })),
        )
        .await?;
    print_link(&link_for(session, &key, &link.nodes)?, link.expires_at)
}

/// A sign-in link for a new device of yours (§15.7): a pairing key enrolled
/// for ten minutes, for `anastroctl login --enroll`, the desktop app or a phone.
pub async fn device_link(session: &Session, context: &str, name: &str) -> anyhow::Result<()> {
    connect_phone(session, context, name, true).await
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

#[cfg(test)]
mod join_tests {
    use super::*;

    #[test]
    fn join_strings_carry_the_key_and_name() {
        let id = SecretKey::generate().public();
        let join = join_string(&id, "Frank's laptop");
        assert!(join.starts_with("anastro-device:"));
        assert_eq!(
            parse_join(&join).unwrap(),
            (id, Some("Frank's laptop".into()))
        );
        assert_eq!(parse_join(&format!("  {id}\n")).unwrap(), (id, None));
        assert_eq!(
            parse_join(&format!("anastro-device:{id}?name=")).unwrap(),
            (id, None)
        );
        assert!(parse_join("anastro-device:nope").is_err());
        assert!(parse_join("KQ7-4MZ").is_err());
    }
}
