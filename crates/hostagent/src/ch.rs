//! Cloud Hypervisor's REST API, on the Unix socket each `cloud-hypervisor`
//! process serves (`--api-socket`). One process per machine, one VM per
//! process.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, bail};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{Method, Request, StatusCode};
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use tokio::net::UnixStream;

/// Any one call; booting returns before the guest has.
const TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
pub struct Ch {
    socket: PathBuf,
}

/// `GET /api/v1/vmm.ping`.
#[derive(Debug, Clone, Deserialize)]
pub struct Ping {
    pub version: String,
}

/// `GET /api/v1/vm.info`.
#[derive(Debug, Clone, Deserialize)]
pub struct Info {
    /// `Created`, `Running`, `Shutdown`, `Paused`.
    pub state: String,
    /// The config it was created with: what a live move's target checks
    /// it has the same of (§9.6).
    #[serde(default)]
    pub config: Option<InfoConfig>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct InfoConfig {
    #[serde(default)]
    pub disks: Option<Vec<InfoDisk>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct InfoDisk {
    pub path: Option<PathBuf>,
    #[serde(default)]
    pub readonly: bool,
}

/// `PUT /api/v1/vm.send-migration` (§9.6): precopy over `destination_url`
/// (`unix:<path>`), pausing for the last copy once it would take no longer
/// than `downtime_ms`, and given up (the VM running on) after `timeout_s`.
#[derive(Debug, Clone, Serialize)]
pub struct SendMigration {
    pub destination_url: String,
    pub downtime_ms: u64,
    pub timeout_s: u64,
}

impl Ch {
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: socket.into(),
        }
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    pub async fn ping(&self) -> anyhow::Result<Ping> {
        Ok(serde_json::from_slice(
            &self.call(Method::GET, "vmm.ping", None).await?,
        )?)
    }

    pub async fn info(&self) -> anyhow::Result<Info> {
        Ok(serde_json::from_slice(
            &self.call(Method::GET, "vm.info", None).await?,
        )?)
    }

    pub async fn create(&self, config: &VmConfig) -> anyhow::Result<()> {
        self.call(Method::PUT, "vm.create", Some(serde_json::to_vec(config)?))
            .await
            .map(drop)
    }

    pub async fn boot(&self) -> anyhow::Result<()> {
        self.put("vm.boot").await
    }

    /// ACPI power button: the guest shuts itself down.
    pub async fn power_button(&self) -> anyhow::Result<()> {
        self.put("vm.power-button").await
    }

    /// Stop the VM at once.
    pub async fn shutdown(&self) -> anyhow::Result<()> {
        self.put("vm.shutdown").await
    }

    pub async fn pause(&self) -> anyhow::Result<()> {
        self.put("vm.pause").await
    }

    pub async fn resume(&self) -> anyhow::Result<()> {
        self.put("vm.resume").await
    }

    pub async fn delete(&self) -> anyhow::Result<()> {
        self.put("vm.delete").await
    }

    /// End the `cloud-hypervisor` process.
    pub async fn shutdown_vmm(&self) -> anyhow::Result<()> {
        self.put("vmm.shutdown").await
    }

    /// Start a live move's sending side; it runs on in the background, and
    /// the process exits once the VM runs on the other side.
    pub async fn send_migration(&self, req: &SendMigration) -> anyhow::Result<()> {
        self.call(
            Method::PUT,
            "vm.send-migration",
            Some(serde_json::to_vec(req)?),
        )
        .await
        .map(drop)
    }

    /// Take a VM in from `receiver_url` (`unix:<path>`, which Cloud
    /// Hypervisor listens on); answers once it runs here, or the move
    /// failed. No timeout: the other side's pace sets it.
    pub async fn receive_migration(&self, receiver_url: &str) -> anyhow::Result<()> {
        let body = serde_json::to_vec(&serde_json::json!({ "receiver_url": receiver_url }))?;
        self.send(Method::PUT, "vm.receive-migration", Some(body))
            .await
            .context("cloud-hypervisor vm.receive-migration")
            .map(drop)
    }

    /// Save the paused VM, its devices' state and its memory, into `dir`
    /// (§9.6). No timeout: the memory takes what the disk takes.
    pub async fn snapshot(&self, dir: &Path) -> anyhow::Result<()> {
        let body = serde_json::to_vec(
            &serde_json::json!({ "destination_url": format!("file://{}", dir.display()) }),
        )?;
        self.send(Method::PUT, "vm.snapshot", Some(body))
            .await
            .context("cloud-hypervisor vm.snapshot")
            .map(drop)
    }

    /// The VM [`Ch::snapshot`] saved in `dir`, paused.
    pub async fn restore(&self, dir: &Path) -> anyhow::Result<()> {
        let body = serde_json::to_vec(
            &serde_json::json!({ "source_url": format!("file://{}", dir.display()) }),
        )?;
        self.send(Method::PUT, "vm.restore", Some(body))
            .await
            .context("cloud-hypervisor vm.restore")
            .map(drop)
    }

    async fn put(&self, action: &str) -> anyhow::Result<()> {
        self.call(Method::PUT, action, None).await.map(drop)
    }

    async fn call(
        &self,
        method: Method,
        action: &str,
        body: Option<Vec<u8>>,
    ) -> anyhow::Result<Bytes> {
        tokio::time::timeout(TIMEOUT, self.send(method, action, body))
            .await
            .with_context(|| format!("{action}: timed out"))?
            .with_context(|| format!("cloud-hypervisor {action}"))
    }

    async fn send(
        &self,
        method: Method,
        action: &str,
        body: Option<Vec<u8>>,
    ) -> anyhow::Result<Bytes> {
        let stream = UnixStream::connect(&self.socket)
            .await
            .with_context(|| format!("connecting to {}", self.socket.display()))?;
        let (mut sender, conn) =
            hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
        tokio::spawn(conn);
        let mut req = Request::builder()
            .method(method)
            .uri(format!("/api/v1/{action}"))
            .header(hyper::header::HOST, "localhost");
        if body.is_some() {
            req = req.header(hyper::header::CONTENT_TYPE, "application/json");
        }
        let req = req.body(Full::new(body.map(Bytes::from).unwrap_or_default()))?;
        let resp = sender.send_request(req).await?;
        let status = resp.status();
        let bytes = resp.into_body().collect().await?.to_bytes();
        if !status.is_success() {
            bail!(
                "{status}: {}",
                String::from_utf8_lossy(&bytes).trim().to_owned()
            );
        }
        Ok(if status == StatusCode::NO_CONTENT {
            Bytes::new()
        } else {
            bytes
        })
    }
}

/// The parts of Cloud Hypervisor's `VmConfig` a machine uses.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VmConfig {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub devices: Vec<Device>,
    pub cpus: Cpus,
    pub memory: Memory,
    pub payload: Payload,
    pub disks: Vec<Disk>,
    pub net: Vec<Net>,
    pub fs: Vec<Fs>,
    pub vsock: Vsock,
    pub rng: Rng,
    pub serial: Console,
    pub console: Console,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Cpus {
    pub boot_vcpus: u32,
    pub max_vcpus: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Memory {
    pub size: u64,
    /// virtio-fs needs the guest's memory shared with `virtiofsd`.
    pub shared: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Payload {
    pub kernel: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initramfs: Option<PathBuf>,
    pub cmdline: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Disk {
    pub path: PathBuf,
    pub readonly: bool,
    /// `Raw`: Cloud Hypervisor won't guess a writable image's format.
    pub image_type: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Net {
    /// A tap the host agent made and bridged.
    pub tap: String,
    pub mac: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Fs {
    pub tag: String,
    /// `virtiofsd`'s vhost-user socket.
    pub socket: PathBuf,
    pub num_queues: u32,
    pub queue_size: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Vsock {
    pub cid: u32,
    /// Hybrid vsock: the host connects here and asks for a port (see
    /// [`crate::guest`]).
    pub socket: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rng {
    pub src: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Console {
    /// `Off`, `File`, `Tty`, `Null`.
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<PathBuf>,
}

/// A stand-in for `cloud-hypervisor`'s API, for tests.
#[cfg(test)]
pub mod mock {
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    use axum::Router;
    use axum::extract::{Path as UrlPath, State};
    use axum::http::StatusCode;
    use axum::routing::{get, put};
    use tokio::net::UnixListener;

    use super::VmConfig;

    #[derive(Debug, Default)]
    pub struct Vm {
        pub config: Option<VmConfig>,
        pub state: String,
        /// Every call, in order.
        pub calls: Vec<String>,
        /// Migrated away: the process has ended.
        pub exited: bool,
        /// What a migration's memory carried, either way.
        pub memory: Vec<u8>,
    }

    pub type Shared = Arc<Mutex<Vm>>;

    /// Serve the API on `socket` until the task is aborted; `on_boot` runs
    /// with the VM's config as it boots.
    pub fn serve(
        socket: &Path,
        on_boot: impl Fn(&VmConfig) + Send + Sync + 'static,
    ) -> (Shared, tokio::task::JoinHandle<()>) {
        let vm: Shared = Arc::default();
        let _ = std::fs::remove_file(socket);
        let listener = UnixListener::bind(socket).expect("bind mock api socket");
        let on_boot: Arc<dyn Fn(&VmConfig) + Send + Sync> = Arc::new(on_boot);
        let app = Router::new()
            .route("/api/v1/vm.send-migration", put(send_migration))
            .route(
                "/api/v1/vm.receive-migration",
                put({
                    let on_boot = on_boot.clone();
                    // Tests' two hosts have different directories.
                    let vsock = socket.with_file_name("vsock.sock");
                    move |State(vm): State<Shared>, body: String| {
                        receive_migration(vm, body, on_boot.clone(), vsock.clone())
                    }
                }),
            )
            .route(
                "/api/v1/vmm.ping",
                get(|| async { r#"{"version":"54.0.0","build_version":"v54.0"}"# }),
            )
            .route(
                "/api/v1/vm.info",
                get(|State(vm): State<Shared>| async move {
                    let vm = vm.lock().unwrap();
                    if vm.config.is_none() {
                        return Err((
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "VM is not created".to_owned(),
                        ));
                    }
                    Ok(format!(r#"{{"state":"{}","config":{{}}}}"#, vm.state))
                }),
            )
            .route(
                "/api/v1/{action}",
                put({
                    let on_boot = on_boot.clone();
                    move |State(vm): State<Shared>,
                          UrlPath(action): UrlPath<String>,
                          body: String| async move {
                        let mut vm = vm.lock().unwrap();
                        vm.calls.push(action.clone());
                        match action.as_str() {
                            "vm.create" => {
                                vm.config = Some(
                                    serde_json::from_str(&body)
                                        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?,
                                );
                                vm.state = "Created".into();
                            }
                            "vm.boot" => {
                                on_boot(vm.config.as_ref().ok_or((
                                    StatusCode::INTERNAL_SERVER_ERROR,
                                    "not created".to_owned(),
                                ))?);
                                vm.state = "Running".into();
                            }
                            "vm.shutdown" | "vm.power-button" => vm.state = "Shutdown".into(),
                            "vm.pause" => vm.state = "Paused".into(),
                            "vm.resume" => vm.state = "Running".into(),
                            "vm.delete" => {
                                vm.config = None;
                            }
                            "vmm.shutdown" => {}
                            // The config stands in for the state and memory.
                            "vm.snapshot" => {
                                if vm.state != "Paused" {
                                    return Err((
                                        StatusCode::INTERNAL_SERVER_ERROR,
                                        "the VM isn't paused".to_owned(),
                                    ));
                                }
                                let dir = file_url(&body, "destination_url")?;
                                let config = serde_json::to_vec(&vm.config).unwrap();
                                std::fs::write(dir.join("config.json"), config).map_err(|e| {
                                    (StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
                                })?;
                            }
                            "vm.restore" => {
                                let dir = file_url(&body, "source_url")?;
                                let config: VmConfig = std::fs::read(dir.join("config.json"))
                                    .ok()
                                    .and_then(|b| serde_json::from_slice(&b).ok())
                                    .ok_or((
                                        StatusCode::INTERNAL_SERVER_ERROR,
                                        "no snapshot".to_owned(),
                                    ))?;
                                on_boot(&config);
                                vm.config = Some(config);
                                vm.state = "Paused".into();
                            }
                            other => return Err((StatusCode::NOT_FOUND, other.to_owned())),
                        }
                        Ok::<_, (StatusCode, String)>(StatusCode::NO_CONTENT)
                    }
                }),
            )
            .with_state(vm.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.ok();
        });
        (vm, task)
    }

    pub fn path(dir: &Path) -> PathBuf {
        dir.join("api.sock")
    }

    fn url(body: &str, field: &str) -> Result<PathBuf, (StatusCode, String)> {
        let v: serde_json::Value =
            serde_json::from_str(body).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
        v[field]
            .as_str()
            .and_then(|u| u.strip_prefix("unix:"))
            .map(PathBuf::from)
            .ok_or((StatusCode::BAD_REQUEST, format!("no {field}")))
    }

    fn file_url(body: &str, field: &str) -> Result<PathBuf, (StatusCode, String)> {
        let v: serde_json::Value =
            serde_json::from_str(body).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
        v[field]
            .as_str()
            .and_then(|u| u.strip_prefix("file://"))
            .map(PathBuf::from)
            .ok_or((StatusCode::BAD_REQUEST, format!("no {field}")))
    }

    fn request(command: u16, len: u64) -> [u8; 16] {
        let mut r = [0u8; 16];
        r[..2].copy_from_slice(&command.to_le_bytes());
        r[8..].copy_from_slice(&len.to_le_bytes());
        r
    }

    /// Cloud Hypervisor's protocol, in short: start, its config, one memory
    /// range, (paused) its state, complete. The process ends once it's done.
    async fn send_migration(
        State(vm): State<Shared>,
        body: String,
    ) -> Result<StatusCode, (StatusCode, String)> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let path = url(&body, "destination_url")?;
        let config = {
            let mut v = vm.lock().unwrap();
            v.calls.push("vm.send-migration".into());
            serde_json::to_vec(
                v.config
                    .as_ref()
                    .ok_or((StatusCode::INTERNAL_SERVER_ERROR, "no VM".to_owned()))?,
            )
            .unwrap()
        };
        tokio::spawn(async move {
            let sent = async {
                let mut s = tokio::net::UnixStream::connect(&path).await?;
                let mut ok = true;
                let answer = async |s: &mut tokio::net::UnixStream| -> std::io::Result<bool> {
                    let mut r = [0u8; 16];
                    s.read_exact(&mut r).await?;
                    Ok(u16::from_le_bytes([r[0], r[1]]) == 1)
                };
                s.write_all(&request(1, 0)).await?;
                ok &= answer(&mut s).await?;
                s.write_all(&request(2, config.len() as u64)).await?;
                s.write_all(&config).await?;
                ok &= answer(&mut s).await?;
                let memory = b"guest memory";
                s.write_all(&request(4, 16)).await?;
                s.write_all(&0u64.to_le_bytes()).await?;
                s.write_all(&(memory.len() as u64).to_le_bytes()).await?;
                s.write_all(memory).await?;
                ok &= answer(&mut s).await?;
                vm.lock().unwrap().state = "Paused".into();
                s.write_all(&request(3, 2)).await?;
                s.write_all(b"{}").await?;
                ok &= answer(&mut s).await?;
                s.write_all(&request(5, 0)).await?;
                ok &= answer(&mut s).await?;
                Ok::<_, std::io::Error>(ok)
            }
            .await;
            let mut v = vm.lock().unwrap();
            if matches!(sent, Ok(true)) {
                v.exited = true;
                v.state = "Shutdown".into();
            } else {
                v.state = "Running".into();
            }
        });
        Ok(StatusCode::NO_CONTENT)
    }

    /// The other side: answers each request, and the VM runs once it's
    /// complete.
    async fn receive_migration(
        vm: Shared,
        body: String,
        on_boot: Arc<dyn Fn(&VmConfig) + Send + Sync>,
        vsock: PathBuf,
    ) -> Result<StatusCode, (StatusCode, String)> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let path = url(&body, "receiver_url")?;
        vm.lock().unwrap().calls.push("vm.receive-migration".into());
        let failed = |e: std::io::Error| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
        let listener = UnixListener::bind(&path).map_err(failed)?;
        let (mut s, _) = listener.accept().await.map_err(failed)?;
        loop {
            let mut r = [0u8; 16];
            s.read_exact(&mut r).await.map_err(failed)?;
            let command = u16::from_le_bytes([r[0], r[1]]);
            let len = u64::from_le_bytes(r[8..].try_into().unwrap()) as usize;
            let mut payload = vec![0; len];
            s.read_exact(&mut payload).await.map_err(failed)?;
            match command {
                2 => {
                    let mut config: VmConfig = serde_json::from_slice(&payload)
                        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
                    config.vsock.socket = vsock.clone();
                    vm.lock().unwrap().config = Some(config);
                }
                4 => {
                    let n = u64::from_le_bytes(payload[8..16].try_into().unwrap()) as usize;
                    let mut data = vec![0; n];
                    s.read_exact(&mut data).await.map_err(failed)?;
                    vm.lock().unwrap().memory = data;
                }
                _ => {}
            }
            s.write_all(&{
                let mut ok = [0u8; 16];
                ok[0] = 1;
                ok
            })
            .await
            .map_err(failed)?;
            if command == 5 {
                let config = {
                    let mut v = vm.lock().unwrap();
                    v.state = "Running".into();
                    v.config.clone().unwrap()
                };
                on_boot(&config);
                return Ok(StatusCode::NO_CONTENT);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(dir: &Path) -> VmConfig {
        VmConfig {
            devices: Vec::new(),
            cpus: Cpus {
                boot_vcpus: 2,
                max_vcpus: 2,
            },
            memory: Memory {
                size: 1 << 30,
                shared: true,
            },
            payload: Payload {
                kernel: "/k".into(),
                initramfs: None,
                cmdline: "console=ttyS0".into(),
            },
            disks: vec![],
            net: vec![],
            fs: vec![],
            vsock: Vsock {
                cid: 3,
                socket: dir.join("vsock.sock"),
            },
            rng: Rng {
                src: "/dev/urandom".into(),
            },
            serial: Console {
                mode: "Off".into(),
                file: None,
            },
            console: Console {
                mode: "Off".into(),
                file: None,
            },
        }
    }

    #[tokio::test]
    async fn lifecycle_against_the_api() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let socket = mock::path(dir.path());
        let booted = std::sync::Arc::new(std::sync::Mutex::new(None));
        let (vm, task) = mock::serve(&socket, {
            let booted = booted.clone();
            move |c| *booted.lock().unwrap() = Some(c.clone())
        });
        let ch = Ch::new(&socket);
        assert_eq!(ch.ping().await.unwrap().version, "54.0.0");
        assert!(ch.info().await.is_err(), "nothing created yet");
        let cfg = config(dir.path());
        ch.create(&cfg).await.unwrap();
        assert_eq!(ch.info().await.unwrap().state, "Created");
        ch.boot().await.unwrap();
        assert_eq!(ch.info().await.unwrap().state, "Running");
        assert_eq!(booted.lock().unwrap().as_ref(), Some(&cfg));
        ch.shutdown().await.unwrap();
        ch.delete().await.unwrap();
        assert_eq!(
            vm.lock().unwrap().calls,
            ["vm.create", "vm.boot", "vm.shutdown", "vm.delete"]
        );
        let err = ch.put("vm.nope").await.unwrap_err();
        assert!(format!("{err:#}").contains("404"), "{err:#}");
        task.abort();
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Device {
    pub path: PathBuf,
}
