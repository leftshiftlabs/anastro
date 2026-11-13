//! A dedicated Tart VM per machine. The VM contains the ordinary guest agent
//! and its own DWFS runner/NFS mount. SSH forwards Unix sockets only; no
//! cluster API, credentials directory, or host filesystem is shared with it.
use crate::supervise::{Supervisor, Unit};
use anastro_agent_proto::MachineSpec;
use anyhow::{Context, ensure};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::process::Command;

pub const GUEST_DIR: &str = "/Users/anastro/.anastro";
pub const WORKSPACE: &str = "/Users/anastro/workspace";

#[derive(Debug, Clone)]
pub struct Tart {
    pub binary: String,
    pub home: PathBuf,
    pub image: String,
    pub ssh: String,
    pub identity: PathBuf,
    /// The base image's SSH host key, provisioned by the operator. Clones
    /// share that key, checked using the fixed alias anastro-tart-guest.
    pub known_hosts: PathBuf,
    pub upstream: PathBuf,
    pub deny: Vec<String>,
    pub max_vms: usize,
}

pub fn name(id: uuid::Uuid) -> String {
    format!("anastro-{id}")
}
fn unit(id: uuid::Uuid, suffix: &str) -> String {
    format!("anastro-{suffix}-{id}")
}

impl Tart {
    async fn call(&self, args: &[&str]) -> anyhow::Result<String> {
        let out = tokio::time::timeout(
            Duration::from_secs(120),
            Command::new(&self.binary)
                .env("TART_HOME", &self.home)
                // Stopped clones still belong to machines. Tart's automatic
                // pruning must never collect them when another clone starts.
                .env("TART_NO_AUTO_PRUNE", "1")
                .kill_on_drop(true)
                .args(args)
                .output(),
        )
        .await??;
        ensure!(
            out.status.success(),
            "tart {}: {}",
            args.first().unwrap_or(&""),
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(String::from_utf8_lossy(&out.stdout).trim().into())
    }

    fn ssh_args(&self, ip: &str) -> Vec<String> {
        vec![
            "-i".into(),
            self.identity.display().to_string(),
            "-oBatchMode=yes".into(),
            "-oIdentitiesOnly=yes".into(),
            "-oStrictHostKeyChecking=yes".into(),
            "-oHostKeyAlias=anastro-tart-guest".into(),
            format!("-oUserKnownHostsFile={}", self.known_hosts.display()),
            "-oConnectTimeout=10".into(),
            "-oServerAliveInterval=10".into(),
            "-oServerAliveCountMax=3".into(),
            format!("root@{ip}"),
        ]
    }

    pub async fn prepare(
        &self,
        id: uuid::Uuid,
        dir: &Path,
        spec: &MachineSpec,
    ) -> anyhow::Result<()> {
        ensure!(
            spec.cpus >= 4 && spec.memory_bytes >= 4 << 30 && spec.disk_bytes >= 64 << 30,
            "macOS needs at least 4 CPUs, 4 GiB memory and a 64 GiB disk"
        );
        ensure!(
            !spec
                .capabilities
                .iter()
                .any(|c| crate::devices::exclusive(c)),
            "GPU/USB VFIO passthrough is Linux-only; Tart exposes its virtual GPU"
        );
        let name = name(id);
        let marker = dir.join("tart.created");
        if !marker.exists() {
            // Cloning may have committed before the host agent crashed while
            // writing its marker. Adopt that clone instead of overwriting it.
            let names = self.call(&["list", "--source", "local", "--quiet"]).await?;
            if !names.lines().any(|n| n == name) {
                self.call(&["clone", &self.image, &name])
                    .await
                    .context("cloning the configured Tart base image")?;
            }
            std::fs::write(&marker, &name)?;
        }
        self.call(&[
            "set",
            &name,
            "--cpu",
            &spec.cpus.to_string(),
            "--memory",
            &(spec.memory_bytes >> 20).to_string(),
            "--disk-size",
            &spec.disk_bytes.div_ceil(1 << 30).to_string(),
        ])
        .await?;
        Ok(())
    }

    pub fn run_argv(&self, id: uuid::Uuid) -> Vec<String> {
        let mut args = vec![
            "/usr/bin/env".into(),
            format!("TART_HOME={}", self.home.display()),
            "TART_NO_AUTO_PRUNE=1".into(),
            self.binary.clone(),
            "run".into(),
            name(id),
            "--no-graphics".into(),
            "--no-clipboard".into(),
            "--net-softnet".into(),
        ];
        if !self.deny.is_empty() {
            args.push(format!("--net-softnet-block={}", self.deny.join(",")));
        }
        args
    }

    pub async fn connect(
        &self,
        id: uuid::Uuid,
        dir: &Path,
        supervisor: &Supervisor,
    ) -> anyhow::Result<()> {
        let ip = self.call(&["ip", &name(id), "--wait", "60"]).await?;
        let _: std::net::IpAddr = ip.parse().context("tart ip returned an invalid address")?;
        let mut argv = vec![self.ssh.clone()];
        let mut args = self.ssh_args(&ip);
        // All forwarded endpoints are Unix sockets with filesystem access
        // controls. Reverse forwards reach only the three restricted host APIs.
        let target = args.pop().expect("SSH target");
        args.extend([
            "-T".into(),
            "-oExitOnForwardFailure=yes".into(),
            "-oStreamLocalBindUnlink=yes".into(),
        ]);
        for socket in ["guest", "dwfsd"] {
            args.extend([
                "-L".into(),
                format!(
                    "{}:{GUEST_DIR}/{}",
                    dir.join(format!("{socket}.sock")).display(),
                    if socket == "guest" {
                        "agent/guest.sock"
                    } else {
                        "dwfsd.sock"
                    }
                ),
            ]);
        }
        for (remote, local) in [
            ("upstream", dir.join("upstream.sock")),
            (
                "host",
                anastro_agent_proto::secrets::host_socket(
                    &dir.join("guest.sock"),
                    anastro_agent_proto::secrets::HOST_PORT,
                ),
            ),
            (
                "gateway",
                anastro_agent_proto::secrets::host_socket(
                    &dir.join("guest.sock"),
                    anastro_agent_proto::secrets::GATEWAY_PORT,
                ),
            ),
        ] {
            args.extend([
                "-R".into(),
                format!("{GUEST_DIR}/{remote}.sock:{}", local.display()),
            ]);
        }
        args.push(target);
        args.push(format!("chown root:staff {GUEST_DIR}/host.sock {GUEST_DIR}/gateway.sock && chmod 660 {GUEST_DIR}/host.sock {GUEST_DIR}/gateway.sock && exec sleep 2147483647"));
        argv.extend(args);
        supervisor
            .start(&Unit {
                name: unit(id, "vfs"),
                argv,
                user: None,
                sandboxed: false,
                writable: vec![],
            })
            .await
    }

    pub async fn hold(&self, id: uuid::Uuid, hold: bool) -> anyhow::Result<()> {
        let ip = self.call(&["ip", &name(id)]).await?;
        let mut command = Command::new(&self.ssh);
        command
            .kill_on_drop(true)
            .args(self.ssh_args(&ip))
            .arg(if hold {
                "pkill -STOP -u anastro || test $? = 1"
            } else {
                "pkill -CONT -u anastro || test $? = 1"
            });
        let status = tokio::time::timeout(Duration::from_secs(30), command.status()).await??;
        ensure!(status.success(), "could not pause/resume the Mac sandbox");
        Ok(())
    }

    /// Stop sandbox processes while keeping root-owned DWFS and SSH alive
    /// for the final checkpoint. The next boot reloads the guest launch daemon.
    pub async fn quiesce(&self, id: uuid::Uuid) -> anyhow::Result<()> {
        let ip = self.call(&["ip", &name(id)]).await?;
        let status = tokio::time::timeout(Duration::from_secs(45), Command::new(&self.ssh).kill_on_drop(true).args(self.ssh_args(&ip))
            .arg("launchctl bootout system/dev.anastro.guest 2>/dev/null || true; \
                  pkill -TERM -u anastro 2>/dev/null || true; \
                  for attempt in $(seq 1 15); do pgrep -u anastro >/dev/null || break; sleep 1; done; \
                  pkill -KILL -u anastro 2>/dev/null || true; \
                  for attempt in $(seq 1 5); do pgrep -u anastro >/dev/null || break; sleep 1; done; \
                  if pgrep -u anastro >/dev/null; then exit 1; fi; /bin/sync").status()).await??;
        ensure!(status.success(), "could not quiesce the Mac sandbox");
        Ok(())
    }

    pub async fn stop(&self, id: uuid::Uuid) -> anyhow::Result<()> {
        self.call(&["stop", &name(id)]).await.map(drop)
    }
    pub async fn delete(&self, id: uuid::Uuid, dir: &Path) -> anyhow::Result<()> {
        if dir.join("tart.created").exists() || dir.join("machine.json").exists() {
            let names = self.call(&["list", "--source", "local", "--quiet"]).await?;
            if names.lines().any(|n| n == name(id)) {
                self.call(&["delete", &name(id)]).await?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn transport_pins_keys_and_shares_no_host_directories() {
        let t = Tart {
            binary: "tart".into(),
            home: "/vms/tart".into(),
            image: "base".into(),
            ssh: "ssh".into(),
            identity: "/key".into(),
            known_hosts: "/known".into(),
            upstream: "/upstream".into(),
            deny: vec!["10.0.0.0/8".into()],
            max_vms: 2,
        };
        let argv = t.run_argv(uuid::Uuid::nil());
        assert!(argv.contains(&"--net-softnet".into()));
        assert!(argv.contains(&"--net-softnet-block=10.0.0.0/8".into()));
        assert!(!argv.iter().any(|a| a.starts_with("--dir")));
        assert!(
            t.ssh_args("192.168.64.2")
                .contains(&"-oStrictHostKeyChecking=yes".into())
        );
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;
    use crate::vm::{
        Manager, Settings,
        tests::{desired, spec, until},
    };
    use anastro_agent_proto::{DesiredState, Environment, ObservedState, Resources, WorkspaceSpec};
    use std::os::unix::fs::PermissionsExt;

    #[tokio::test]
    async fn tart_create_adopt_checkpoint_stop_resume_and_destroy() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let log = dir.path().join("calls");
        let binary = dir.path().join("tart");
        std::fs::write(&binary, format!("#!/bin/sh\necho \"$*\" >> {}\ntest \"$TART_NO_AUTO_PRUNE\" = 1 || exit 9\ncase \"$1\" in\n run) exec /bin/sleep 300;;\n ip) echo 192.168.64.2;;\n clone) echo \"$3\" > {}/name;;\n list) test ! -f {}/name || cat {}/name;;\n *) exit 0;;\nesac\n",log.display(),dir.path().display(),dir.path().display(),dir.path().display())).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        let ssh = dir.path().join("ssh");
        std::fs::write(&ssh, format!("#!/bin/sh\necho \"ssh $*\" >> {}\ncase \" $* \" in *' -T '*) exec /bin/sleep 300;; *) exit 0;; esac\n",log.display())).unwrap();
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o700)).unwrap();
        let settings = Settings {
            tart: Some(Tart {
                binary: binary.display().to_string(),
                home: dir.path().join("tart-home"),
                image: "prepared-base".into(),
                ssh: ssh.display().to_string(),
                identity: dir.path().join("identity"),
                known_hosts: dir.path().join("known"),
                upstream: dir.path().join("upstream.sock"),
                deny: vec!["10.0.0.0/8".into()],
                max_vms: 2,
            }),
            devices: Default::default(),
            vm_dir: dir.path().join("vms"),
            workspaces: dir.path().join("host-workspaces"),
            dwfsd: None,
            guest: None,
            nix: None,
            cloud_hypervisor: String::new(),
            virtiofsd: String::new(),
            virtiofsd_sandbox: String::new(),
            vm_user: None,
            net: None,
            capacity: Resources {
                cpus: 16,
                memory_bytes: 32 << 30,
                disk_bytes: 1 << 40,
            },
        };
        let vmm = std::sync::Arc::new(crate::vm::fake::Vmm::default());
        let supervisor = Supervisor::Fake(vmm.clone());
        let manager = Manager::open(settings.clone(), supervisor.clone())
            .await
            .unwrap();
        let id = uuid::Uuid::new_v4();
        let vm_dir = settings.vm_dir.join("machines").join(id.to_string());
        std::fs::create_dir_all(&vm_dir).unwrap();
        let dwfsd = crate::dwfsd::fake::serve(&vm_dir.join("dwfsd.sock"));
        let mut image = spec("mac");
        image.environment = Environment::Macos;
        image.cpus = 4;
        image.memory_bytes = 8 << 30;
        image.disk_bytes = 64 << 30;
        image.workspace = Some(WorkspaceSpec {
            org: uuid::Uuid::new_v4(),
            workspace: uuid::Uuid::new_v4(),
            branch: uuid::Uuid::new_v4(),
        });
        let run = [desired(id, 1, DesiredState::Running, image.clone())];
        until(&manager, &run, |s| {
            s.iter().any(|m| m.state == ObservedState::Running)
        })
        .await;
        assert!(dwfsd.calls().iter().any(|c| c.contains("mount")));
        let calls = std::fs::read_to_string(&log).unwrap();
        assert!(calls.contains("prepared-base"));
        assert!(calls.contains("--cpu 4 --memory 8192 --disk-size 64"));
        let tunnel = vmm.argvs.lock().unwrap()[&format!("anastro-vfs-{id}")].join(" ");
        assert!(tunnel.contains("agent/guest.sock"));
        assert!(tunnel.contains("upstream.sock"));
        assert!(
            !settings.workspaces.join(id.to_string()).exists(),
            "workspace belongs inside the VM"
        );
        // A new host agent adopts both detached processes and the existing mount.
        let adopted = Manager::open(settings.clone(), supervisor.clone())
            .await
            .unwrap();
        assert_eq!(adopted.observed()[0].state, ObservedState::Running);
        // Losing only SSH must not power off the VM or re-clone its disk.
        supervisor.stop(&unit(id, "vfs")).await.unwrap();
        let adopted = Manager::open(settings, supervisor).await.unwrap();
        assert_eq!(adopted.observed()[0].state, ObservedState::Starting);
        until(&adopted, &run, |s| {
            s.iter().any(|m| m.state == ObservedState::Starting)
        })
        .await;
        until(&adopted, &run, |s| {
            s.iter().any(|m| m.state == ObservedState::Running)
        })
        .await;
        // A failed upload must retain the VM, its mounted workspace and record
        // even when the control plane requests destruction.
        dwfsd
            .fail_handover
            .store(true, std::sync::atomic::Ordering::Relaxed);
        until(&adopted, &[], |s| {
            s.iter()
                .any(|m| m.error.as_deref().is_some_and(|e| e.contains("durable")))
        })
        .await;
        let calls = std::fs::read_to_string(&log).unwrap();
        assert!(
            !calls
                .lines()
                .any(|l| l.starts_with("stop ") || l.starts_with("delete "))
        );
        assert!(vm_dir.join("machine.json").exists());
        assert!(
            vmm.argvs
                .lock()
                .unwrap()
                .contains_key(&format!("anastro-vm-{id}"))
        );
        dwfsd
            .fail_handover
            .store(false, std::sync::atomic::Ordering::Relaxed);
        let stop = [desired(id, 2, DesiredState::Stopped, image.clone())];
        until(&adopted, &stop, |s| {
            s.iter().any(|m| m.state == ObservedState::Stopped)
        })
        .await;
        assert!(dwfsd.calls().iter().any(|c| c.starts_with("unmount")));
        let calls = dwfsd.calls();
        assert!(
            calls
                .iter()
                .position(|c| c == "handover release=true")
                .unwrap()
                < calls.iter().position(|c| c.starts_with("unmount")).unwrap()
        );
        // A real base image creates its sockets again at boot.
        let run = [desired(id, 3, DesiredState::Running, image)];
        until(&adopted, &run, |s| {
            s.iter().any(|m| m.state == ObservedState::Running)
        })
        .await;
        until(&adopted, &[], |s| s.is_empty()).await;
        let calls = std::fs::read_to_string(&log).unwrap();
        assert_eq!(calls.lines().filter(|l| l.starts_with("clone ")).count(), 1);
        assert!(calls.contains(&format!("delete {}", name(id))));
        assert!(!vm_dir.exists());
    }
}
