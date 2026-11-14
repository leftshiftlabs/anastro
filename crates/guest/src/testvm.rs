//! Boots the guest image under Cloud Hypervisor, as the host agent does, with
//! a virtiofs workspace and hybrid vsock, for tests that need a real guest
//! (`just kvm-test`; the host agent's tests can use it too). Linux with
//! `/dev/kvm` only.
//!
//! [`VmConfig::from_env`] finds everything from the environment the KVM test
//! container sets: `ANASTRO_GUEST_BASE` (the `guest-base` package: `kernel`,
//! `rootfs.img`, `cmdline`), `CLOUD_HYPERVISOR` and `VIRTIOFSD`.

use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use anastro_agent_proto::guest::{
    GuestEvent, GuestRequest, VSOCK_PORT, hybrid_connect_line, read_frame, write_request,
};
use anastro_agent_proto::{ExecEvent, ExecRequest};
use anyhow::{Context, bail};
use tokio::io::{AsyncReadExt, AsyncWriteExt, ReadHalf, WriteHalf};
use tokio::net::UnixStream;
use tokio::process::{Child, Command};
use tokio::time::{Instant, sleep, timeout};

#[derive(Debug, Clone)]
pub struct VmConfig {
    pub cloud_hypervisor: PathBuf,
    pub virtiofsd: PathBuf,
    /// `Image` on aarch64, `vmlinux` (PVH) on x86_64.
    pub kernel: PathBuf,
    /// The read-only root (`/dev/vda`).
    pub rootfs: PathBuf,
    pub cmdline: String,
    /// Shared as the virtiofs tag `workspace`.
    pub workspace: Option<PathBuf>,
    /// The machine's own disk (`/dev/vdb`): the root overlay's upper layer.
    pub disk: Option<PathBuf>,
    pub cpus: u32,
    pub memory_mib: u64,
    /// Sockets and the serial console's log.
    pub run_dir: PathBuf,
}

impl VmConfig {
    pub fn from_env(run_dir: impl Into<PathBuf>) -> anyhow::Result<Self> {
        let base = PathBuf::from(
            std::env::var_os("ANASTRO_GUEST_BASE").context("ANASTRO_GUEST_BASE isn't set")?,
        );
        let tool = |var: &str, default: &str| {
            std::env::var_os(var).map_or_else(|| PathBuf::from(default), PathBuf::from)
        };
        Ok(Self {
            cloud_hypervisor: tool("CLOUD_HYPERVISOR", "cloud-hypervisor"),
            virtiofsd: tool("VIRTIOFSD", "virtiofsd"),
            kernel: base.join("kernel"),
            rootfs: base.join("rootfs.img"),
            cmdline: std::fs::read_to_string(base.join("cmdline"))
                .context("reading the guest's cmdline")?
                .trim()
                .to_owned(),
            workspace: None,
            disk: None,
            cpus: 2,
            memory_mib: 512,
            run_dir: run_dir.into(),
        })
    }
}

pub struct TestVm {
    ch: Child,
    _virtiofsd: Option<Child>,
    vsock: PathBuf,
    console: PathBuf,
}

impl TestVm {
    /// Starts the VM and waits for the agent to answer a ping.
    pub async fn boot(cfg: &VmConfig) -> anyhow::Result<Self> {
        std::fs::create_dir_all(&cfg.run_dir)?;
        let vsock = cfg.run_dir.join("vsock.sock");
        let fs_sock = cfg.run_dir.join("virtiofs.sock");
        let console = cfg.run_dir.join("console.log");
        for p in [&vsock, &fs_sock, &console] {
            let _ = std::fs::remove_file(p);
        }

        let virtiofsd = match &cfg.workspace {
            Some(dir) => {
                let child = Command::new(&cfg.virtiofsd)
                    .arg(format!("--socket-path={}", fs_sock.display()))
                    .arg(format!("--shared-dir={}", dir.display()))
                    .args(["--cache=auto", "--xattr", "--sandbox=chroot"])
                    .stdout(Stdio::null())
                    .stderr(log_file(&cfg.run_dir.join("virtiofsd.log"))?)
                    .kill_on_drop(true)
                    .spawn()
                    .context("starting virtiofsd")?;
                wait_for(&fs_sock, Duration::from_secs(5)).await?;
                Some(child)
            }
            None => None,
        };

        let mut cmd = Command::new(&cfg.cloud_hypervisor);
        cmd.arg("--kernel")
            .arg(&cfg.kernel)
            .args(["--cmdline", &cfg.cmdline])
            .arg("--disk")
            .arg(format!(
                "path={},readonly=on,image_type=raw",
                cfg.rootfs.display()
            ));
        if let Some(disk) = &cfg.disk {
            cmd.arg(format!("path={},image_type=raw", disk.display()));
        }
        cmd.args(["--cpus", &format!("boot={}", cfg.cpus)])
            .args(["--memory", &format!("size={}M,shared=on", cfg.memory_mib)])
            .args(["--vsock", &format!("cid=3,socket={}", vsock.display())])
            .args(["--serial", &format!("file={}", console.display())])
            .args(["--console", "off"]);
        if virtiofsd.is_some() {
            cmd.args([
                "--fs",
                &format!("tag=workspace,socket={}", fs_sock.display()),
            ]);
        }
        let ch = cmd
            .stdout(log_file(&cfg.run_dir.join("cloud-hypervisor.log"))?)
            .stderr(log_file(&cfg.run_dir.join("cloud-hypervisor.err"))?)
            .kill_on_drop(true)
            .spawn()
            .context("starting cloud-hypervisor")?;

        let mut vm = Self {
            ch,
            _virtiofsd: virtiofsd,
            vsock,
            console,
        };
        let logs = |vm: &Self, last: Option<anyhow::Error>| {
            let read = |f: &str| std::fs::read_to_string(cfg.run_dir.join(f)).unwrap_or_default();
            format!(
                "last error: {last:?}\n--- cloud-hypervisor ---\n{}{}\n--- virtiofsd ---\n{}\n--- console ---\n{}",
                read("cloud-hypervisor.log"),
                read("cloud-hypervisor.err"),
                read("virtiofsd.log"),
                vm.console()
            )
        };
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut last = None;
        loop {
            if let Some(status) = vm.ch.try_wait()? {
                bail!(
                    "cloud-hypervisor exited ({status}) before the agent answered\n{}",
                    logs(&vm, last)
                );
            }
            match timeout(Duration::from_secs(2), vm.ping()).await {
                Ok(Ok(_)) => return Ok(vm),
                Ok(Err(e)) => last = Some(e),
                Err(_) => last = Some(anyhow::anyhow!("ping timed out")),
            }
            if Instant::now() > deadline {
                bail!("the agent didn't answer in 60s\n{}", logs(&vm, last));
            }
            sleep(Duration::from_millis(200)).await;
        }
    }

    /// What the guest wrote to its serial console.
    pub fn console(&self) -> String {
        std::fs::read_to_string(&self.console).unwrap_or_default()
    }

    /// A new connection to the agent, with `req` sent on it.
    pub async fn request(&self, req: &GuestRequest) -> anyhow::Result<Conn> {
        let mut conn = connect_hybrid(&self.vsock, VSOCK_PORT).await?;
        write_request(&mut conn, req).await?;
        let (r, w) = tokio::io::split(conn);
        Ok(Conn { r, w })
    }

    pub async fn ping(&self) -> anyhow::Result<String> {
        match self.request(&GuestRequest::Ping).await?.recv().await? {
            Some(GuestEvent::Ready { version, .. }) => Ok(version),
            other => bail!("ping: {other:?}"),
        }
    }

    /// A request answered by one [`GuestEvent::Done`].
    pub async fn call(&self, req: &GuestRequest) -> anyhow::Result<()> {
        match self.request(req).await?.recv().await? {
            Some(GuestEvent::Done) => Ok(()),
            other => bail!("{req:?}: {other:?}"),
        }
    }

    pub async fn exec(&self, req: ExecRequest) -> anyhow::Result<ExecResult> {
        self.request(&GuestRequest::Exec(req))
            .await?
            .exec_result()
            .await
    }

    /// Waits for Cloud Hypervisor to exit, as it does when the guest powers off.
    pub async fn wait(&mut self, within: Duration) -> anyhow::Result<ExitStatus> {
        timeout(within, self.ch.wait())
            .await
            .context("the VM didn't exit")?
            .map_err(Into::into)
    }
}

pub struct Conn {
    pub r: ReadHalf<UnixStream>,
    pub w: WriteHalf<UnixStream>,
}

impl Conn {
    pub async fn send(&mut self, req: &GuestRequest) -> anyhow::Result<()> {
        Ok(write_request(&mut self.w, req).await?)
    }

    pub async fn recv(&mut self) -> anyhow::Result<Option<GuestEvent>> {
        Ok(read_frame(&mut self.r).await?)
    }

    /// Collects an exec's events until its exit.
    pub async fn exec_result(&mut self) -> anyhow::Result<ExecResult> {
        let mut res = ExecResult::default();
        loop {
            match self.recv().await? {
                Some(GuestEvent::Exec(ExecEvent::Stdout { data })) => res.stdout += &data,
                Some(GuestEvent::Exec(ExecEvent::Stderr { data })) => res.stderr += &data,
                Some(GuestEvent::Exec(ExecEvent::Error { message })) => res.errors.push(message),
                Some(GuestEvent::Attached { .. }) => {}
                Some(GuestEvent::Exec(ExecEvent::Exit { code, signal })) => {
                    res.code = code;
                    res.signal = signal;
                    return Ok(res);
                }
                Some(other) => bail!("unexpected {other:?}"),
                None if !res.errors.is_empty() => return Ok(res),
                None => bail!("the connection closed before the exit"),
            }
        }
    }
}

#[derive(Debug, Default)]
pub struct ExecResult {
    pub stdout: String,
    pub stderr: String,
    pub code: Option<i32>,
    pub signal: Option<i32>,
    pub errors: Vec<String>,
}

/// Connects to a guest's vsock port through Cloud Hypervisor's Unix socket.
pub async fn connect_hybrid(socket: &Path, port: u32) -> anyhow::Result<UnixStream> {
    let mut s = UnixStream::connect(socket)
        .await
        .with_context(|| format!("connecting to {}", socket.display()))?;
    s.write_all(hybrid_connect_line(port).as_bytes()).await?;
    // Byte by byte: what follows the line is the guest's.
    let mut line = Vec::new();
    loop {
        let b = s.read_u8().await.context("vsock: no answer to CONNECT")?;
        if b == b'\n' {
            break;
        }
        line.push(b);
        if line.len() > 64 {
            bail!("vsock: bad answer to CONNECT");
        }
    }
    if !line.starts_with(b"OK ") {
        bail!("vsock: {}", String::from_utf8_lossy(&line));
    }
    Ok(s)
}

fn log_file(path: &Path) -> anyhow::Result<Stdio> {
    Ok(std::fs::File::create(path)
        .with_context(|| format!("creating {}", path.display()))?
        .into())
}

async fn wait_for(path: &Path, within: Duration) -> anyhow::Result<()> {
    let deadline = Instant::now() + within;
    while !path.exists() {
        if Instant::now() > deadline {
            bail!("{} didn't appear", path.display());
        }
        sleep(Duration::from_millis(20)).await;
    }
    Ok(())
}
