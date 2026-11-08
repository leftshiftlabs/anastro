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
        let on_boot = Arc::new(on_boot);
        let app = Router::new()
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
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(dir: &Path) -> VmConfig {
        VmConfig {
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
