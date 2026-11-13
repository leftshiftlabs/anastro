//! Git credentials and secrets for this host's machines (§19.3, §19.6): what
//! the host agent asks `apid` for on a machine's behalf, holds in memory, and
//! hands the machine just in time.
//!
//! - At each start of a machine (its first command after a boot) the host
//!   agent sends `apid` the workspace's `[[secret]]` declarations and gets
//!   the values back: env secrets go into every process it starts there,
//!   file secrets into the workspace's local layer (§13.5), and every value
//!   into the machine's scrub set. It asks again every `recheck_secs`, with
//!   the version it holds, so revocations land without reading 1Password.
//! - Machines ask for git credentials on vsock port
//!   [`HOST_PORT`](anastro_agent_proto::secrets::HOST_PORT), which reaches the
//!   machine's own socket here: kept in memory until shortly before they
//!   expire, never written into the workspace.
//! - A machine in a project that turns machine tokens on (§17.4) gets one at
//!   each start: `OPENAI_API_KEY` and `ANTHROPIC_API_KEY`, with base URLs at
//!   the guest agent's loopback listener, which reaches [`crate::gateway`]
//!   here. It's asked for again before it expires; scrubbed like a secret.
//! - A machine that stops loses its values, file secrets and token.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anastro_agent_proto::ObservedState;
use anastro_agent_proto::secrets::{
    ANTHROPIC_BASE_URL, DeclaredSecret, GATEWAY_PORT, GitCredential, GitCredentialRequest,
    HOST_PORT, HostReply, HostRequest, InferenceTokenRequest, MachineInference, MachineSecrets,
    OPENAI_BASE_URL, SaveSecret, SecretTarget, SecretsRequest, host_socket,
};
use anastro_iroh_transport::Client;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::gateway::{GatewayBody, GatewayRequest};
use crate::scrub;
use crate::vm::{Machine, Manager};

/// The session with `apid` the agent keeps, for calls outside heartbeats.
#[derive(Default)]
pub struct ControlLink {
    client: Mutex<Option<Client>>,
}

impl ControlLink {
    pub fn set(&self, client: Option<Client>) {
        *self.client.lock().expect("link") = client;
    }

    pub async fn call<Req: serde::Serialize, Resp: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        body: &Req,
    ) -> anyhow::Result<Resp> {
        let client = self
            .client
            .lock()
            .expect("link")
            .clone()
            .ok_or_else(|| anyhow::anyhow!("no control-plane node is reachable"))?;
        crate::agent::call(&client, path, body).await
    }
}

/// Where answers come from: `apid` in production, a stand-in in tests.
pub trait Source: Send + Sync + 'static {
    fn secrets<'a>(
        &'a self,
        machine: Uuid,
        req: &'a SecretsRequest,
    ) -> futures::future::BoxFuture<'a, anyhow::Result<MachineSecrets>>;
    fn git_credential<'a>(
        &'a self,
        machine: Uuid,
        req: &'a GitCredentialRequest,
    ) -> futures::future::BoxFuture<'a, anyhow::Result<GitCredential>>;
    fn save<'a>(
        &'a self,
        machine: Uuid,
        req: &'a SaveSecret,
    ) -> futures::future::BoxFuture<'a, anyhow::Result<anastro_agent_proto::secrets::SecretSaved>>;
    fn inference_token<'a>(
        &'a self,
        machine: Uuid,
        req: &'a InferenceTokenRequest,
    ) -> futures::future::BoxFuture<'a, anyhow::Result<MachineInference>>;
    /// A gateway request checked by the host: model endpoints, smart-HTTP
    /// pushes or signed commits under `/v1/agent/machines/{machine}/...`.
    fn gateway(
        &self,
        machine: Uuid,
        req: GatewayRequest,
    ) -> futures::future::BoxFuture<'_, anyhow::Result<hyper::Response<GatewayBody>>>;
}

impl Source for ControlLink {
    fn secrets<'a>(
        &'a self,
        machine: Uuid,
        req: &'a SecretsRequest,
    ) -> futures::future::BoxFuture<'a, anyhow::Result<MachineSecrets>> {
        Box::pin(async move {
            self.call(&format!("/v1/agent/machines/{machine}/secrets"), req)
                .await
        })
    }

    fn git_credential<'a>(
        &'a self,
        machine: Uuid,
        req: &'a GitCredentialRequest,
    ) -> futures::future::BoxFuture<'a, anyhow::Result<GitCredential>> {
        Box::pin(async move {
            self.call(&format!("/v1/agent/machines/{machine}/git-credential"), req)
                .await
        })
    }

    fn save<'a>(
        &'a self,
        machine: Uuid,
        req: &'a SaveSecret,
    ) -> futures::future::BoxFuture<'a, anyhow::Result<anastro_agent_proto::secrets::SecretSaved>>
    {
        Box::pin(async move {
            self.call(&format!("/v1/agent/machines/{machine}/secrets/save"), req)
                .await
        })
    }

    fn inference_token<'a>(
        &'a self,
        machine: Uuid,
        req: &'a InferenceTokenRequest,
    ) -> futures::future::BoxFuture<'a, anyhow::Result<MachineInference>> {
        Box::pin(async move {
            self.call(
                &format!("/v1/agent/machines/{machine}/inference-token"),
                req,
            )
            .await
        })
    }

    fn gateway(
        &self,
        _: Uuid,
        req: GatewayRequest,
    ) -> futures::future::BoxFuture<'_, anyhow::Result<hyper::Response<GatewayBody>>> {
        use http_body_util::BodyExt;
        Box::pin(async move {
            let client = self
                .client
                .lock()
                .expect("link")
                .clone()
                .ok_or_else(|| anyhow::anyhow!("no control-plane node is reachable"))?;
            Ok(client.send_streaming(req).await?.map(|b| b.boxed()))
        })
    }
}

/// What a machine was given for its current boot.
struct Delivered {
    boot_count: u64,
    boot: Uuid,
    version: Option<String>,
    /// Git identity, and the env secrets by variable.
    env: BTreeMap<String, String>,
    /// Workspace-relative paths of the file secrets written.
    files: Vec<String>,
    scrub: scrub::Shared,
    checked: Option<Instant>,
    recheck: Duration,
    /// The machine token, if its project has them on (§17.4).
    token: Option<Token>,
    token_checked: Option<Instant>,
    token_recheck: Duration,
    /// Every token this boot was given: a process started with an older
    /// one has the current one swapped in by [`crate::gateway`].
    issued: Vec<String>,
}

struct Token {
    value: String,
    expires_at: OffsetDateTime,
}

/// A token is replaced once it's this close to expiring.
const TOKEN_MARGIN: time::Duration = time::Duration::minutes(15);

impl Delivered {
    fn token_due(&self) -> bool {
        self.token_checked
            .is_none_or(|t| t.elapsed() >= self.token_recheck)
            || self
                .token
                .as_ref()
                .is_some_and(|t| t.expires_at - TOKEN_MARGIN <= OffsetDateTime::now_utc())
    }

    /// The secrets' env, over the machine token's (a project's own
    /// `OPENAI_API_KEY` secret wins).
    fn env(&self) -> BTreeMap<String, String> {
        let mut env = BTreeMap::new();
        if let Some(t) = &self.token {
            for (k, v) in [
                ("OPENAI_BASE_URL", OPENAI_BASE_URL),
                ("OPENAI_API_KEY", &t.value),
                ("ANTHROPIC_BASE_URL", ANTHROPIC_BASE_URL),
                ("ANTHROPIC_API_KEY", &t.value),
            ] {
                env.insert(k.to_owned(), v.to_owned());
            }
        }
        env.extend(self.env.clone());
        env
    }

    fn scrub_tokens(&self) {
        let mut patterns = self.scrub.write().expect("patterns");
        for t in &self.issued {
            patterns.add("machine-token", t);
        }
    }
}

/// What a command in the machine runs with.
pub struct Session {
    pub env: BTreeMap<String, String>,
    pub scrub: scrub::Shared,
}

/// Git credentials kept for a machine, by `host/owner/repo`.
type Credentials = HashMap<String, GitCredential>;

pub struct Delivery {
    source: Arc<dyn Source>,
    workspaces: PathBuf,
    machines: Mutex<HashMap<Uuid, Arc<tokio::sync::Mutex<Delivered>>>>,
    credentials: Mutex<HashMap<Uuid, Credentials>>,
}

/// A credential is reused until this long before it expires.
const CREDENTIAL_MARGIN: time::Duration = time::Duration::minutes(5);

impl Delivery {
    pub fn new(source: Arc<dyn Source>, workspaces: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            source,
            workspaces,
            machines: Mutex::default(),
            credentials: Mutex::default(),
        })
    }

    pub(crate) fn source(&self) -> &dyn Source {
        &*self.source
    }

    fn workspace(&self, id: Uuid) -> PathBuf {
        self.workspaces.join(id.to_string())
    }

    /// The machine's entry, emptied if it booted since.
    async fn entry(&self, m: &Machine) -> tokio::sync::OwnedMutexGuard<Delivered> {
        let entry = self
            .machines
            .lock()
            .expect("machines")
            .entry(m.id)
            .or_insert_with(|| {
                Arc::new(tokio::sync::Mutex::new(Delivered {
                    boot_count: u64::MAX,
                    boot: Uuid::nil(),
                    version: None,
                    env: BTreeMap::new(),
                    files: Vec::new(),
                    scrub: scrub::Shared::default(),
                    checked: None,
                    recheck: Duration::ZERO,
                    token: None,
                    token_checked: None,
                    token_recheck: Duration::ZERO,
                    issued: Vec::new(),
                }))
            })
            .clone();
        let mut d = entry.lock_owned().await;
        if d.boot_count != m.boots() {
            self.clear_remote(m, &d).await;
            self.clear(m.id, &mut d);
            d.boot_count = m.boots();
            d.boot = Uuid::now_v7();
            d.checked = None;
            d.token = None;
            d.token_checked = None;
            d.issued.clear();
        }
        d
    }

    /// The machine's environment and scrub set for a command, asking `apid`
    /// first if this is a new boot or it's time to check again. Without
    /// `apid`, a running machine keeps what it has.
    pub async fn session(&self, m: &Machine) -> Session {
        let mut d = self.entry(m).await;
        if d.checked.is_none_or(|t| t.elapsed() >= d.recheck) {
            self.refresh(m, &mut d).await;
        }
        if d.token_due() {
            self.refresh_token(m.id, &mut d).await;
        }
        Session {
            env: d.env(),
            scrub: d.scrub.clone(),
        }
    }

    /// For a gateway request from inside the machine that presents `token`:
    /// the current machine token if `token` is one this boot was given, to
    /// swap in, asking `apid` for one first if it's due or `renew`.
    pub async fn swap_token(&self, m: &Machine, token: &str, renew: bool) -> Option<String> {
        let mut d = self.entry(m).await;
        if !d.issued.iter().any(|t| t == token) {
            return None;
        }
        if renew || d.token_due() {
            self.refresh_token(m.id, &mut d).await;
        }
        d.token.as_ref().map(|t| t.value.clone())
    }

    async fn refresh_token(&self, id: Uuid, d: &mut Delivered) {
        let req = InferenceTokenRequest { boot: d.boot };
        d.token_checked = Some(Instant::now());
        let got = match self.source.inference_token(id, &req).await {
            Ok(got) => got,
            Err(e) => {
                tracing::warn!(machine = %id, error = format!("{e:#}"), "asking for the machine's token");
                d.token_recheck = Duration::from_secs(10);
                return;
            }
        };
        d.token_recheck = Duration::from_secs(got.recheck_secs.clamp(1, 3600));
        match (got.token, got.expires_at) {
            (Some(value), Some(expires_at)) => {
                if !d.issued.contains(&value) {
                    d.issued.push(value.clone());
                }
                d.token = Some(Token { value, expires_at });
                d.scrub_tokens();
                tracing::info!(machine = %id, %expires_at, "delivered the machine's inference token");
            }
            _ => {
                if d.token.take().is_some() {
                    tracing::info!(machine = %id, reason = got.reason.as_deref().unwrap_or(""), "the machine has no inference token any more");
                }
            }
        }
    }

    async fn refresh(&self, m: &Machine, d: &mut Delivered) {
        let id = m.id;
        let declared = if m.macos() {
            remote_declared(&m.vsock()).await
        } else {
            declared(&self.workspace(id))
        };
        let req = SecretsRequest {
            boot: d.boot,
            declared,
            have: d.version.clone(),
        };
        let got = match self.source.secrets(id, &req).await {
            Ok(got) => got,
            Err(e) => {
                tracing::warn!(machine = %id, error = format!("{e:#}"), "asking for the machine's secrets");
                d.checked = Some(Instant::now());
                d.recheck = Duration::from_secs(10);
                return;
            }
        };
        d.checked = Some(Instant::now());
        d.recheck = Duration::from_secs(got.recheck_secs.clamp(1, 3600));
        for w in &got.withheld {
            tracing::info!(machine = %id, name = w.name, reason = ?w.reason, detail = w.detail, "secret withheld");
        }
        if got.unchanged {
            return;
        }
        self.clear_remote(m, d).await;
        self.clear(id, d);
        d.version = Some(got.version);
        let mut patterns = scrub::Patterns::default();
        d.env = got.env;
        for s in got.secrets {
            patterns.add(&s.name, &s.value);
            match s.target {
                SecretTarget::Env { var } => {
                    d.env.insert(var, s.value);
                }
                SecretTarget::File { path, mode } => {
                    let written = if m.macos() {
                        crate::guest::workspace_write(&m.vsock(), &path, mode, &s.value).await
                    } else {
                        write_file(&self.workspace(id), &path, mode, &s.value)
                    };
                    match written {
                        Ok(()) => d.files.push(path),
                        Err(e) => {
                            tracing::warn!(machine = %id, path, error = format!("{e:#}"), "writing a file secret")
                        }
                    }
                }
            }
        }
        *d.scrub.write().expect("patterns") = patterns;
        d.scrub_tokens();
        tracing::info!(machine = %id, env = d.env.len(), files = d.files.len(), "delivered the machine's secrets");
    }

    async fn clear_remote(&self, m: &Machine, d: &Delivered) {
        if m.macos() {
            for path in &d.files {
                let _ = crate::guest::workspace_remove(&m.vsock(), path).await;
            }
        }
    }

    pub async fn clear_machine_files(&self, m: &Machine) {
        let entry = self.machines.lock().expect("machines").get(&m.id).cloned();
        if let Some(entry) = entry {
            let d = entry.lock().await;
            self.clear_remote(m, &d).await;
        }
    }

    /// Drop the values and remove the file secrets.
    fn clear(&self, id: Uuid, d: &mut Delivered) {
        for path in d.files.drain(..) {
            let _ = remove_file(&self.workspace(id), &path);
        }
        d.env.clear();
        d.version = None;
        // Output already in flight keeps being scrubbed of the old values.
        self.credentials.lock().expect("credentials").remove(&id);
    }

    /// Machines that stopped or went: their values and files go (§19.6).
    pub fn release_stopped(&self, manager: &Manager) {
        let gone: Vec<_> = {
            let machines = self.machines.lock().expect("machines");
            machines
                .iter()
                .filter(|(id, _)| {
                    manager
                        .get(**id)
                        .is_none_or(|m| m.state() != ObservedState::Running)
                })
                .map(|(id, d)| (*id, d.clone()))
                .collect()
        };
        for (id, d) in gone {
            if let Ok(mut d) = d.try_lock() {
                self.clear(id, &mut d);
                d.token = None;
                d.issued.clear();
                tracing::info!(machine = %id, "released the machine's secrets");
            }
            self.machines.lock().expect("machines").remove(&id);
        }
    }

    /// A machine's own request on its host port.
    pub async fn answer(&self, m: &Machine, req: HostRequest) -> HostReply {
        let error = |e: anyhow::Error| HostReply::Error {
            message: format!("{e:#}"),
        };
        match req {
            HostRequest::GitCredential(req) => {
                let key = credential_key(&req);
                let now = OffsetDateTime::now_utc();
                let cached = self
                    .credentials
                    .lock()
                    .expect("credentials")
                    .get(&m.id)
                    .and_then(|c| c.get(&key))
                    .filter(|c| c.expires_at - CREDENTIAL_MARGIN > now)
                    .cloned();
                if let Some(c) = cached {
                    return HostReply::GitCredential(c);
                }
                match self.source.git_credential(m.id, &req).await {
                    Ok(c) => {
                        self.credentials
                            .lock()
                            .expect("credentials")
                            .entry(m.id)
                            .or_default()
                            .insert(key, c.clone());
                        HostReply::GitCredential(c)
                    }
                    Err(e) => error(e),
                }
            }
            HostRequest::GitReject(req) => {
                if let Some(c) = self.credentials.lock().expect("credentials").get_mut(&m.id) {
                    c.remove(&credential_key(&req));
                }
                HostReply::Done
            }
            HostRequest::SaveSecret(mut req) => {
                // Scrubbed from now on, whatever apid makes of it, and out
                // of the command shown on the approval card.
                let session = self.session(m).await;
                {
                    let mut patterns = session.scrub.write().expect("patterns");
                    patterns.add(&req.name, &req.value);
                    req.command = req.command.map(|c| {
                        String::from_utf8_lossy(&patterns.scrub(c.as_bytes())).into_owned()
                    });
                }
                match self.source.save(m.id, &req).await {
                    Ok(saved) => HostReply::Saved(saved),
                    Err(e) => error(e),
                }
            }
        }
    }
}

async fn remote_declared(socket: &Path) -> Vec<DeclaredSecret> {
    #[derive(serde::Deserialize)]
    struct File {
        #[serde(default)]
        secret: Vec<DeclaredSecret>,
    }
    crate::guest::workspace_read(socket, ".dwfs.toml", crate::workspace_file::CONFIG_MAX)
        .await
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .and_then(|s| toml::from_str::<File>(&s).ok())
        .map(|f| f.secret)
        .unwrap_or_default()
}

fn credential_key(req: &GitCredentialRequest) -> String {
    let path = req
        .path
        .as_deref()
        .unwrap_or("")
        .trim_start_matches('/')
        .to_ascii_lowercase();
    let mut parts = path.split('/');
    let owner = parts.next().unwrap_or("");
    let repo = parts.next().unwrap_or("").trim_end_matches(".git");
    format!("{}/{owner}/{repo}", req.host.to_ascii_lowercase())
}

/// The workspace's `[[secret]]`s (§19.5); none if `.dwfs.toml` doesn't parse.
pub fn declared(workspace: &Path) -> Vec<DeclaredSecret> {
    #[derive(serde::Deserialize)]
    struct File {
        #[serde(default)]
        secret: Vec<DeclaredSecret>,
    }
    let Ok(text) = crate::workspace_file::read_string(
        workspace,
        ".dwfs.toml",
        crate::workspace_file::CONFIG_MAX,
    ) else {
        return Vec::new();
    };
    match toml::from_str::<File>(&text) {
        Ok(f) => f.secret,
        Err(e) => {
            tracing::warn!(workspace = %workspace.display(), error = %e, "reading .dwfs.toml's [[secret]]s");
            Vec::new()
        }
    }
}

/// A file secret, inside the workspace, with its mode from the start.
fn write_file(workspace: &Path, rel: &str, mode: u32, value: &str) -> anyhow::Result<()> {
    with_secret_parent(workspace, rel, true, |parent, name| {
        write_file_at(parent, name, mode, value)
    })
}

/// Remove a file secret without resolving any part of its recorded path through
/// a symlink.
fn remove_file(workspace: &Path, rel: &str) -> anyhow::Result<()> {
    with_secret_parent(workspace, rel, false, remove_file_at)
}

/// Open each parent from the descriptor for the one before it. Once opened, a
/// directory remains the operation's parent even if the machine renames it and
/// puts a symlink in its old place.
fn with_secret_parent<T>(
    workspace: &Path,
    rel: &str,
    create: bool,
    operation: impl FnOnce(&std::os::fd::OwnedFd, &str) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    use anyhow::Context;
    use rustix::fs::{Mode, OFlags};

    let parts: Vec<_> = rel.split('/').collect();
    anyhow::ensure!(
        !rel.starts_with('/')
            && parts
                .iter()
                .all(|part| !part.is_empty() && *part != "." && *part != ".."),
        "{rel:?} isn't inside the workspace"
    );
    let (&name, parents) = parts.split_last().expect("a valid path has a file name");

    let directory_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW;
    let mut parent = rustix::fs::open(workspace, directory_flags, Mode::empty())
        .with_context(|| format!("opening workspace {}", workspace.display()))?;
    for component in parents {
        match rustix::fs::openat(&parent, *component, directory_flags, Mode::empty()) {
            Ok(next) => parent = next,
            Err(e) if create && e == rustix::io::Errno::NOENT => {
                match rustix::fs::mkdirat(&parent, *component, Mode::from(0o777)) {
                    Ok(()) => {}
                    // The machine may have created the entry after openat.
                    Err(e) if e == rustix::io::Errno::EXIST => {}
                    Err(e) => return Err(e).context("creating a secret file directory"),
                }
                parent = rustix::fs::openat(&parent, *component, directory_flags, Mode::empty())
                    .context("opening a newly created secret file directory")?;
            }
            Err(e) => return Err(e).context("opening a secret file directory"),
        }
    }
    operation(&parent, name)
}

/// Atomically put a new regular file at `name`. `renameat` replaces the final
/// directory entry itself, so a symlink there is never followed.
fn write_file_at(
    parent: &std::os::fd::OwnedFd,
    name: &str,
    mode: u32,
    value: &str,
) -> anyhow::Result<()> {
    use anyhow::Context;
    use rustix::fs::{AtFlags, Mode, OFlags};
    use std::io::Write;

    let temporary = format!(".anastro-secret-{}.tmp", Uuid::new_v4());
    let result = (|| {
        let fd = rustix::fs::openat(
            parent,
            temporary.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW,
            Mode::from_bits_truncate(mode as _),
        )
        .context("creating a temporary secret file")?;
        rustix::fs::fchmod(&fd, Mode::from_bits_truncate(mode as _))
            .context("setting a secret file's mode")?;
        let mut file = std::fs::File::from(fd);
        file.write_all(value.as_bytes())
            .context("writing a temporary secret file")?;
        file.sync_all().context("syncing a temporary secret file")?;
        drop(file);
        rustix::fs::renameat(parent, temporary.as_str(), parent, name)
            .context("replacing a secret file")?;
        Ok(())
    })();
    if result.is_err() {
        let _ = rustix::fs::unlinkat(parent, temporary.as_str(), AtFlags::empty());
    }
    result
}

fn remove_file_at(parent: &std::os::fd::OwnedFd, name: &str) -> anyhow::Result<()> {
    rustix::fs::unlinkat(parent, name, rustix::fs::AtFlags::empty())?;
    Ok(())
}

/// Each machine's host ports: Unix sockets beside its vsock socket, only
/// Cloud Hypervisor's user can reach, served while the machine exists. One
/// for requests from inside it, one for its gateway traffic.
pub async fn serve_host_ports(
    manager: Arc<Manager>,
    delivery: Arc<Delivery>,
    owner: Option<(u32, u32)>,
) {
    let mut listening: HashMap<Uuid, tokio::task::JoinHandle<()>> = HashMap::new();
    loop {
        let machines = manager.machines();
        listening.retain(|id, task| {
            let keep = machines.iter().any(|m| m.id == *id) && !task.is_finished();
            if !keep {
                task.abort();
            }
            keep
        });
        for m in machines {
            if listening.contains_key(&m.id) || !m.dir().exists() {
                continue;
            }
            let bound = bind(&host_socket(&m.vsock(), HOST_PORT), owner)
                .and_then(|host| Ok((host, bind(&host_socket(&m.vsock(), GATEWAY_PORT), owner)?)));
            match bound {
                Ok((host, gateway)) => {
                    let delivery = delivery.clone();
                    let upstream = if m.macos() {
                        bind(&m.dir().join("upstream.sock"), owner).ok()
                    } else {
                        None
                    };
                    let manager = manager.clone();
                    listening.insert(
                        m.id,
                        tokio::spawn(async move {
                            tokio::join!(
                                async {
                                    if let Some(listener) = upstream {
                                        crate::mac_upstream::serve(listener, manager, m.id).await;
                                    } else {
                                        std::future::pending::<()>().await;
                                    }
                                },
                                host_port(host, m.clone(), delivery.clone()),
                                crate::gateway::serve(gateway, m.clone(), delivery),
                            );
                        }),
                    );
                }
                Err(e) => {
                    tracing::warn!(machine = %m.id, error = format!("{e:#}"), "binding the machine's host port")
                }
            }
        }
        delivery.release_stopped(&manager);
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

fn bind(path: &Path, owner: Option<(u32, u32)>) -> anyhow::Result<tokio::net::UnixListener> {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::remove_file(path);
    let listener = tokio::net::UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    if let Some((uid, gid)) = owner {
        std::os::unix::fs::chown(path, Some(uid), Some(gid))?;
    }
    Ok(listener)
}

async fn host_port(listener: tokio::net::UnixListener, m: Arc<Machine>, delivery: Arc<Delivery>) {
    use anastro_agent_proto::guest::{read_frame, write_frame};
    loop {
        let Ok((mut stream, _)) = listener.accept().await else {
            return;
        };
        let (m, delivery) = (m.clone(), delivery.clone());
        tokio::spawn(async move {
            let reply = match read_frame::<HostRequest>(&mut stream).await {
                Ok(Some(req)) => delivery.answer(&m, req).await,
                Ok(None) => return,
                Err(e) => HostReply::Error {
                    message: format!("bad request: {e}"),
                },
            };
            m.touch();
            let _ = write_frame(&mut stream, &reply).await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET_CONFIG: &str = "format = 1\n[[secret]]\nname = \"K\"\nenv = \"K\"\n";

    #[test]
    fn declarations_and_files() {
        let dir = tempfile::tempdir().unwrap();
        assert!(declared(dir.path()).is_empty());
        std::fs::write(
            dir.path().join(".dwfs.toml"),
            "format = 1\n[[secret]]\nname = \"K\"\nenv = \"K\"\n[[secret]]\nname = \"e\"\npath = \".env\"\nmode = \"0600\"\n",
        )
        .unwrap();
        let d = declared(dir.path());
        assert_eq!(d.len(), 2);
        assert_eq!(d[1].path.as_deref(), Some(".env"));

        write_file(dir.path(), "config/.env", 0o640, "A=1").unwrap();
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::metadata(dir.path().join("config/.env")).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o640);
        assert!(write_file(dir.path(), "../x", 0o600, "").is_err());
    }

    #[tokio::test]
    async fn remote_secret_declarations_use_the_config_limit() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let socket = dir.path().join("guest.sock");
        let guest = crate::guest::fake::serve_direct(&socket, || {});
        let workspace = crate::guest::fake::workspace(&socket);
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(workspace.join(".dwfs.toml"), SECRET_CONFIG).unwrap();

        let declarations = remote_declared(&socket).await;
        assert_eq!(declarations.len(), 1);
        assert_eq!(declarations[0].name, "K");
        assert_eq!(
            crate::guest::fake::workspace_reads(&socket),
            [(
                ".dwfs.toml".to_owned(),
                crate::workspace_file::CONFIG_MAX as u64
            )]
        );
        guest.abort();
    }

    #[cfg(unix)]
    #[test]
    fn declarations_reject_symlinked_and_oversized_config() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("workspace");
        let outside = dir.path().join("outside.toml");
        std::fs::create_dir(&workspace).unwrap();
        std::fs::write(&outside, SECRET_CONFIG).unwrap();

        let input = workspace.join(".dwfs.toml");
        symlink(&outside, &input).unwrap();
        assert!(declared(&workspace).is_empty());

        std::fs::remove_file(&input).unwrap();
        let file = std::fs::File::create(&input).unwrap();
        file.set_len(crate::workspace_file::CONFIG_MAX as u64 + 1)
            .unwrap();
        assert!(declared(&workspace).is_empty());
    }

    #[test]
    fn file_secrets_reject_parent_symlinks() {
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), workspace.path().join("out")).unwrap();

        assert!(write_file(workspace.path(), "out/.env", 0o600, "x").is_err());
        assert!(remove_file(workspace.path(), "out/.env").is_err());
        assert!(!outside.path().join(".env").exists());
    }

    #[test]
    fn file_secret_write_stays_in_open_parent_after_substitution() {
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(workspace.path().join("config")).unwrap();
        std::fs::write(workspace.path().join("config/.env"), "old").unwrap();
        std::fs::write(outside.path().join(".env"), "outside").unwrap();

        with_secret_parent(workspace.path(), "config/.env", false, |parent, name| {
            std::fs::rename(
                workspace.path().join("config"),
                workspace.path().join("original-config"),
            )?;
            std::os::unix::fs::symlink(outside.path(), workspace.path().join("config"))?;
            write_file_at(parent, name, 0o600, "secret")
        })
        .unwrap();

        assert_eq!(
            std::fs::read_to_string(outside.path().join(".env")).unwrap(),
            "outside"
        );
        assert_eq!(
            std::fs::read_to_string(workspace.path().join("original-config/.env")).unwrap(),
            "secret"
        );
    }

    #[test]
    fn file_secret_write_replaces_final_symlink_without_following_it() {
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("target");
        std::fs::write(&target, "outside").unwrap();
        std::os::unix::fs::symlink(&target, workspace.path().join("secret")).unwrap();

        write_file(workspace.path(), "secret", 0o640, "inside").unwrap();

        assert_eq!(std::fs::read_to_string(&target).unwrap(), "outside");
        assert!(
            !std::fs::symlink_metadata(workspace.path().join("secret"))
                .unwrap()
                .is_symlink()
        );
        assert_eq!(
            std::fs::read_to_string(workspace.path().join("secret")).unwrap(),
            "inside"
        );
    }

    #[test]
    fn file_secret_cleanup_unlinks_a_replacement_not_its_target() {
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("target");
        std::fs::write(&target, "outside").unwrap();
        write_file(workspace.path(), "secret", 0o600, "secret").unwrap();
        std::fs::remove_file(workspace.path().join("secret")).unwrap();
        std::os::unix::fs::symlink(&target, workspace.path().join("secret")).unwrap();

        remove_file(workspace.path(), "secret").unwrap();

        assert_eq!(std::fs::read_to_string(&target).unwrap(), "outside");
        assert!(!workspace.path().join("secret").exists());
    }

    #[test]
    fn file_secret_cleanup_stays_in_open_parent_after_substitution() {
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(workspace.path().join("config")).unwrap();
        std::fs::write(workspace.path().join("config/.env"), "secret").unwrap();
        std::fs::write(outside.path().join(".env"), "outside").unwrap();

        with_secret_parent(workspace.path(), "config/.env", false, |parent, name| {
            std::fs::rename(
                workspace.path().join("config"),
                workspace.path().join("original-config"),
            )?;
            std::os::unix::fs::symlink(outside.path(), workspace.path().join("config"))?;
            remove_file_at(parent, name)
        })
        .unwrap();

        assert_eq!(
            std::fs::read_to_string(outside.path().join(".env")).unwrap(),
            "outside"
        );
        assert!(!workspace.path().join("original-config/.env").exists());
    }

    #[test]
    fn credential_keys_name_the_repository() {
        let req = |path: &str| GitCredentialRequest {
            protocol: "https".into(),
            host: "GitHub.com".into(),
            path: Some(path.into()),
        };
        assert_eq!(credential_key(&req("Acme/API.git")), "github.com/acme/api");
        assert_eq!(
            credential_key(&req("acme/api/info/refs")),
            "github.com/acme/api"
        );
    }
}
