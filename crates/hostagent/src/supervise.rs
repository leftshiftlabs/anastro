//! Running each machine's `cloud-hypervisor` and `virtiofsd` so that they
//! outlive the host agent: a restarted host agent finds them running and
//! adopts them (§2.3). Under systemd each is a transient unit in
//! `workloads.slice`, capped by `node.worker.max_cpu`/`max_memory`; without
//! systemd (a container) each is a detached process with a pid file.

use std::path::PathBuf;

use anyhow::Context;
use tokio::process::Command;

use crate::command;

/// A process to keep running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    /// `anastro-vm-<machine>`, `anastro-vfs-<machine>`.
    pub name: String,
    pub argv: Vec<String>,
    /// Run as this user, rather than root.
    pub user: Option<String>,
    /// Sandboxed by systemd (`ProtectSystem=strict` and more), writing only `writable`.
    pub sandboxed: bool,
    /// The only paths it may write.
    pub writable: Vec<PathBuf>,
}

#[derive(Debug, Clone)]
pub enum Supervisor {
    Systemd {
        slice: String,
    },
    /// Pid files and output go in `dir`.
    Detached {
        dir: PathBuf,
    },
    #[cfg(test)]
    Fake(std::sync::Arc<crate::vm::fake::Vmm>),
}

impl Supervisor {
    pub async fn start(&self, unit: &Unit) -> anyhow::Result<()> {
        match self {
            Self::Systemd { slice } => {
                // A unit that failed before is still loaded under its name.
                let _ = Command::new("systemctl")
                    .args(["reset-failed", &unit.name])
                    .output()
                    .await;
                let mut cmd = Command::new("systemd-run");
                cmd.arg(format!("--unit={}", unit.name))
                    .arg(format!("--slice={slice}"))
                    .args(["--collect", "--quiet"])
                    .args(["--property=KillMode=mixed", "--property=TimeoutStopSec=20"]);
                // Stopped after the host agent, which saves the machines
                // first when the host goes down (§9.6).
                if let Some(me) = own_unit() {
                    cmd.arg(format!("--property=Before={me}"));
                }
                if unit.sandboxed {
                    cmd.arg("--property=LimitMEMLOCK=infinity");
                    for p in [
                        "NoNewPrivileges=yes",
                        "PrivateTmp=yes",
                        "ProtectHome=yes",
                        "ProtectSystem=strict",
                        "ProtectKernelTunables=yes",
                        "ProtectKernelModules=yes",
                        "ProtectControlGroups=yes",
                    ] {
                        cmd.arg(format!("--property={p}"));
                    }
                    for path in &unit.writable {
                        cmd.arg(format!("--property=ReadWritePaths={}", path.display()));
                    }
                }
                if let Some(user) = &unit.user {
                    cmd.arg(format!("--uid={user}"))
                        .arg(format!("--gid={user}"))
                        .arg("--property=SupplementaryGroups=kvm");
                }
                cmd.arg("--").args(&unit.argv);
                command(&mut cmd).await
            }
            Self::Detached { dir } => {
                std::fs::create_dir_all(dir)?;
                let log = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(dir.join(format!("{}.log", unit.name)))?;
                let (program, args) = unit.argv.split_first().context("empty argv")?;
                let mut cmd = Command::new(program);
                cmd.args(args)
                    .stdin(std::process::Stdio::null())
                    .stdout(log.try_clone()?)
                    .stderr(log)
                    // Not in the host agent's process group: its signals aren't theirs.
                    .process_group(0);
                if let Some(user) = &unit.user {
                    // Detached mode is for containers, where the tools run as root.
                    tracing::warn!(
                        unit = unit.name,
                        user,
                        "detached: running as root, not as the VM user"
                    );
                }
                let mut child = cmd.spawn().with_context(|| format!("starting {program}"))?;
                let pid = child.id().context("no pid")?;
                std::fs::write(self.pid_file(&unit.name), format!("{pid}\n"))?;
                // Reap it, while this process lives.
                tokio::spawn(async move {
                    let _ = child.wait().await;
                });
                Ok(())
            }
            #[cfg(test)]
            Self::Fake(vmm) => vmm.start(unit),
        }
    }

    pub async fn stop(&self, name: &str) -> anyhow::Result<()> {
        match self {
            Self::Systemd { .. } => {
                let _ = Command::new("systemctl")
                    .args(["stop", name])
                    .output()
                    .await;
                Ok(())
            }
            Self::Detached { .. } => {
                let Some(pid) = self.pid(name) else {
                    return Ok(());
                };
                let _ = Command::new("kill").arg(pid.to_string()).output().await;
                for i in 0..100 {
                    if !alive(pid).await {
                        break;
                    }
                    if i == 50 {
                        let _ = Command::new("kill")
                            .args(["-KILL", &pid.to_string()])
                            .output()
                            .await;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
                let _ = std::fs::remove_file(self.pid_file(name));
                Ok(())
            }
            #[cfg(test)]
            Self::Fake(vmm) => {
                vmm.stop(name);
                Ok(())
            }
        }
    }

    pub async fn running(&self, name: &str) -> bool {
        match self {
            Self::Systemd { .. } => Command::new("systemctl")
                .args(["is-active", "--quiet", name])
                .status()
                .await
                .is_ok_and(|s| s.success()),
            Self::Detached { .. } => match self.pid(name) {
                Some(pid) => alive(pid).await,
                None => false,
            },
            #[cfg(test)]
            Self::Fake(vmm) => vmm.running(name),
        }
    }

    fn pid_file(&self, name: &str) -> PathBuf {
        match self {
            Self::Detached { dir } => dir.join(format!("{name}.pid")),
            _ => unreachable!("only detached units have pid files"),
        }
    }

    fn pid(&self, name: &str) -> Option<u32> {
        std::fs::read_to_string(self.pid_file(name))
            .ok()?
            .trim()
            .parse()
            .ok()
    }
}

/// A process that exists and isn't a zombie.
async fn alive(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            // `<pid> (<comm>) <state> ...`; comm may hold spaces and parens.
            Ok(stat) => stat
                .rsplit_once(')')
                .and_then(|(_, rest)| rest.split_whitespace().next())
                .is_some_and(|state| state != "Z" && state != "X"),
            Err(_) => false,
        }
    }
    #[cfg(not(target_os = "linux"))]
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .output()
        .await
        .is_ok_and(|o| o.status.success())
}

/// The systemd unit this process runs in, from its cgroup.
fn own_unit() -> Option<String> {
    let cgroup = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    cgroup
        .lines()
        .find_map(|l| l.strip_prefix("0::"))?
        .rsplit('/')
        .next()
        .filter(|u| u.ends_with(".service"))
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn detached_processes() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let sup = Supervisor::Detached {
            dir: dir.path().to_owned(),
        };
        let unit = Unit {
            name: "anastro-test".into(),
            argv: vec!["sleep".into(), "30".into()],
            user: None,
            sandboxed: false,
            writable: vec![],
        };
        assert!(!sup.running(&unit.name).await);
        sup.start(&unit).await.unwrap();
        assert!(sup.running(&unit.name).await);
        sup.stop(&unit.name).await.unwrap();
        assert!(!sup.running(&unit.name).await);
    }
}
