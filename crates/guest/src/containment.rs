//! Kernel process containment for commands, terminals, and Chromium.
//!
//! Linux guests put each tree in a cgroup v2 before the requested program
//! starts. `pids.max` bounds both each tree and their aggregate, and
//! `cgroup.kill` reaches descendants after double-fork, reparenting, or
//! `setsid(2)`. The requested program sees its group as the root of a private
//! cgroup namespace and has no `CAP_SYS_ADMIN`, so root inside the guest cannot
//! move itself to an ancestor. macOS has no equivalent per-operation backend
//! in this crate. Production macOS guests therefore reject commands, terminals,
//! and browsers before spawning them. The standalone test fixture may run
//! without containment because it is not a production listener.

#[cfg(target_os = "linux")]
use std::collections::HashMap;
#[cfg(target_os = "linux")]
use std::ffi::{OsStr, OsString};
#[cfg(target_os = "linux")]
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
#[cfg(target_os = "linux")]
use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::sync::Arc;
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use anyhow::Context;

/// Processes allowed in one command or terminal tree, including its leader.
pub const SESSION_PROCESS_LIMIT: usize = 64;
/// Chromium uses several utility and renderer children under one browser.
pub const BROWSER_PROCESS_LIMIT: usize = 256;

/// All containment groups created by one guest agent.
#[derive(Clone)]
pub struct Containments {
    #[cfg(target_os = "linux")]
    root: Option<Arc<LinuxRoot>>,
    #[cfg(target_os = "macos")]
    test_fixture: bool,
}

/// One process tree's kernel containment.
pub struct Containment {
    #[cfg(target_os = "linux")]
    group: Option<LinuxGroup>,
}

#[cfg(target_os = "linux")]
struct LinuxRoot {
    path: PathBuf,
    launcher: PathBuf,
    next: AtomicU64,
    cleaned: AtomicBool,
}

#[cfg(target_os = "linux")]
struct LinuxGroup {
    path: PathBuf,
    launcher: PathBuf,
    cleaned: AtomicBool,
}

#[cfg(target_os = "linux")]
const ENV_PREFIX: &str = "ANASTRO_GUEST_TARGET_ENV_";
#[cfg(target_os = "macos")]
const MACOS_UNAVAILABLE: &str = "complete descendant process containment is unavailable on macOS";

impl Containments {
    #[cfg(test)]
    pub(crate) fn disabled() -> Self {
        Self {
            #[cfg(target_os = "linux")]
            root: None,
            #[cfg(target_os = "macos")]
            test_fixture: true,
        }
    }

    /// Establish containment. Only the explicitly marked test listener may
    /// run without a delegated cgroup hierarchy.
    pub fn new(test_fixture: bool, aggregate_limit: usize) -> anyhow::Result<Self> {
        #[cfg(target_os = "linux")]
        {
            match LinuxRoot::new(aggregate_limit, test_fixture) {
                Ok(root) => Ok(Self {
                    root: Some(Arc::new(root)),
                }),
                Err(error) if test_fixture => {
                    crate::agent::log(format!(
                        "process containment unavailable in test fixture: {error:#}"
                    ));
                    Ok(Self { root: None })
                }
                Err(error) => Err(error.context("establishing process containment")),
            }
        }
        #[cfg(target_os = "macos")]
        {
            let _ = aggregate_limit;
            Ok(Self { test_fixture })
        }
    }

    pub fn session(&self) -> Result<Containment, String> {
        self.create("session", SESSION_PROCESS_LIMIT)
    }

    pub fn browser(&self) -> Result<Containment, String> {
        self.create("browser", BROWSER_PROCESS_LIMIT)
    }

    /// Remove the empty agent hierarchy during an orderly shutdown.
    pub fn shutdown(&self) {
        #[cfg(target_os = "linux")]
        if let Some(root) = &self.root {
            root.cleanup();
        }
    }

    fn create(&self, name: &str, limit: usize) -> Result<Containment, String> {
        #[cfg(target_os = "linux")]
        {
            let group = self
                .root
                .as_ref()
                .map(|root| root.create(name, limit))
                .transpose()
                .map_err(|error| format!("creating process containment: {error}"))?;
            Ok(Containment { group })
        }
        #[cfg(target_os = "macos")]
        {
            let _ = (name, limit);
            if self.test_fixture {
                Ok(Containment {})
            } else {
                Err(MACOS_UNAVAILABLE.into())
            }
        }
    }
}

impl Containment {
    /// Wrap a Tokio command so the trusted shell joins the cgroup before it
    /// execs the requested program. No requested code runs outside the
    /// group, and every later fork inherits membership in the kernel.
    pub fn command(
        &self,
        program: impl AsRef<Path>,
        env: &[(String, String)],
    ) -> tokio::process::Command {
        #[cfg(target_os = "linux")]
        if let Some(group) = &self.group {
            let mut command = tokio::process::Command::new(&group.launcher);
            command
                .arg("--attach-cgroup")
                .arg(group.path.join("cgroup.procs"))
                .arg(program.as_ref())
                .env_clear();
            for (key, value) in env {
                command.env(encoded_env_key(key), value);
            }
            return command;
        }
        let mut command = tokio::process::Command::new(program.as_ref());
        command
            .env_clear()
            .envs(env.iter().map(|(key, value)| (key, value)));
        command
    }

    /// The PTY command equivalent of [`Self::command`].
    pub fn pty_command(
        &self,
        program: impl AsRef<Path>,
        env: &[(String, String)],
    ) -> pty_process::Command {
        #[cfg(target_os = "linux")]
        if let Some(group) = &self.group {
            let mut command = pty_process::Command::new(&group.launcher)
                .arg("--attach-cgroup")
                .arg(group.path.join("cgroup.procs"))
                .arg(program.as_ref())
                .env_clear();
            for (key, value) in env {
                command = command.env(encoded_env_key(key), value);
            }
            return command;
        }
        pty_process::Command::new(program.as_ref())
            .env_clear()
            .envs(env.iter().map(|(key, value)| (key, value)))
    }

    /// SIGKILL every member, including descendants that changed session or
    /// parent. This call is idempotent and does not wait for exit.
    pub fn kill(&self) {
        #[cfg(target_os = "linux")]
        if let Some(group) = &self.group {
            group.kill();
        }
    }

    /// Kill the tree and wait until the kernel reports no remaining member.
    /// Session lifetime permits are released only after this returns.
    pub async fn kill_and_wait(&self) {
        #[cfg(target_os = "linux")]
        if let Some(group) = &self.group {
            group.kill_and_wait().await;
        }
    }
}

#[cfg(target_os = "linux")]
impl LinuxRoot {
    fn new(aggregate_limit: usize, test_fixture: bool) -> anyhow::Result<Self> {
        let mount = Path::new("/sys/fs/cgroup");
        let launcher = std::env::current_exe().context("locating the guest agent executable")?;
        require_controller(mount, "pids")?;
        enable_controller(mount, "pids")?;

        let name = if test_fixture {
            format!("anastro-guest-{}", std::process::id())
        } else {
            "anastro-guest".to_owned()
        };
        let path = mount.join(name);
        if path.exists() {
            kill_wait_remove(&path).with_context(|| format!("cleaning {}", path.display()))?;
        }
        std::fs::create_dir(&path).with_context(|| format!("creating {}", path.display()))?;
        let result = (|| {
            write_value(&path.join("pids.max"), aggregate_limit)?;
            verify_limit(&path.join("pids.max"), aggregate_limit)?;
            enable_controller(&path, "pids")?;
            if !path.join("cgroup.kill").is_file() {
                anyhow::bail!("{} has no cgroup.kill", path.display());
            }
            let root = Self {
                path: path.clone(),
                launcher,
                next: AtomicU64::new(0),
                cleaned: AtomicBool::new(false),
            };
            root.probe()?;
            Ok(root)
        })();
        if result.is_err() {
            let _ = kill_wait_remove(&path);
        }
        result
    }

    fn create(&self, name: &str, limit: usize) -> anyhow::Result<LinuxGroup> {
        let number = self.next.fetch_add(1, Ordering::Relaxed);
        let path = self.path.join(format!("{name}-{number}"));
        std::fs::create_dir(&path).with_context(|| format!("creating {}", path.display()))?;
        let result = (|| {
            write_value(&path.join("pids.max"), limit)?;
            verify_limit(&path.join("pids.max"), limit)?;
            if !path.join("cgroup.kill").is_file() {
                anyhow::bail!("{} has no cgroup.kill", path.display());
            }
            Ok(LinuxGroup {
                path: path.clone(),
                launcher: self.launcher.clone(),
                cleaned: AtomicBool::new(false),
            })
        })();
        if result.is_err() {
            let _ = std::fs::remove_dir(&path);
        }
        result
    }

    fn probe(&self) -> anyhow::Result<()> {
        let group = self.create("probe", 1)?;
        let status = std::process::Command::new(&group.launcher)
            .arg("--attach-cgroup")
            .arg(group.path.join("cgroup.procs"))
            .arg("/bin/true")
            .env_clear()
            .status()
            .context("running the process containment probe")?;
        group.cleanup_sync()?;
        anyhow::ensure!(
            status.success(),
            "process containment probe exited {status}"
        );
        Ok(())
    }
}

/// Join a prepared cgroup and replace this trusted helper with the requested
/// program. The helper starts with no request-controlled environment names,
/// so loader and shell startup hooks cannot run before the cgroup move.
#[cfg(target_os = "linux")]
pub fn exec_attached(args: &[String]) -> anyhow::Result<()> {
    use std::os::unix::process::CommandExt;

    anyhow::ensure!(args.len() >= 3, "invalid cgroup attachment invocation");
    std::fs::write(&args[1], b"0").with_context(|| format!("joining {}", args[1]))?;
    isolate_cgroup().context("isolating the process cgroup")?;
    let env = std::env::vars_os()
        .filter_map(|(key, value)| decode_env_key(&key).map(|key| (key, value)))
        .collect::<Vec<_>>();
    let error = std::process::Command::new(&args[2])
        .args(&args[3..])
        .env_clear()
        .envs(env)
        .exec();
    Err(error).context("executing contained program")
}

#[cfg(target_os = "linux")]
fn isolate_cgroup() -> anyhow::Result<()> {
    use rustix::mount::{
        MountFlags, MountPropagationFlags, UnmountFlags, mount, mount_change, unmount,
    };
    use rustix::thread::{
        CapabilitySet, UnshareFlags, capabilities, clear_ambient_capability_set,
        remove_capability_from_bounding_set, set_capabilities, set_no_new_privs,
    };

    // This helper has one thread and has not started an async runtime. Only
    // its mount and cgroup namespace are split from the agent's.
    #[allow(deprecated)]
    rustix::thread::unshare(UnshareFlags::NEWCGROUP | UnshareFlags::NEWNS)?;
    mount_change(
        "/",
        MountPropagationFlags::PRIVATE | MountPropagationFlags::REC,
    )?;
    unmount("/sys/fs/cgroup", UnmountFlags::DETACH)?;
    mount(
        "none",
        "/sys/fs/cgroup",
        "cgroup2",
        MountFlags::RDONLY | MountFlags::NODEV | MountFlags::NOEXEC | MountFlags::NOSUID,
        None,
    )?;

    // The new cgroup namespace makes the session group `/`. Without
    // CAP_SYS_ADMIN, descendants cannot join the agent's namespace or mount
    // another view of the ancestor hierarchy.
    remove_capability_from_bounding_set(CapabilitySet::SYS_ADMIN)?;
    clear_ambient_capability_set()?;
    let mut current = capabilities(None)?;
    current.effective.remove(CapabilitySet::SYS_ADMIN);
    current.permitted.remove(CapabilitySet::SYS_ADMIN);
    current.inheritable.remove(CapabilitySet::SYS_ADMIN);
    set_capabilities(None, current)?;
    set_no_new_privs(true)?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn encoded_env_key(key: &str) -> String {
    let mut encoded = String::with_capacity(ENV_PREFIX.len() + key.len() * 2);
    encoded.push_str(ENV_PREFIX);
    for byte in key.as_bytes() {
        use std::fmt::Write;
        write!(&mut encoded, "{byte:02x}").expect("writing to a string cannot fail");
    }
    encoded
}

#[cfg(target_os = "linux")]
fn decode_env_key(key: &OsStr) -> Option<OsString> {
    let encoded = key.as_bytes().strip_prefix(ENV_PREFIX.as_bytes())?;
    if encoded.len() % 2 != 0 {
        return None;
    }
    let mut bytes = Vec::with_capacity(encoded.len() / 2);
    for pair in encoded.as_chunks::<2>().0 {
        let pair = std::str::from_utf8(pair).ok()?;
        bytes.push(u8::from_str_radix(pair, 16).ok()?);
    }
    Some(OsString::from_vec(bytes))
}

#[cfg(target_os = "linux")]
impl Drop for LinuxRoot {
    fn drop(&mut self) {
        self.cleanup();
    }
}

#[cfg(target_os = "linux")]
impl LinuxRoot {
    fn cleanup(&self) {
        if !self.cleaned.swap(true, Ordering::AcqRel) {
            let _ = kill_wait_remove(&self.path);
        }
    }
}

#[cfg(target_os = "linux")]
impl LinuxGroup {
    fn kill(&self) {
        if !self.cleaned.load(Ordering::Acquire) {
            let _ = std::fs::write(self.path.join("cgroup.kill"), b"1");
        }
    }

    async fn kill_and_wait(&self) {
        if self.cleaned.load(Ordering::Acquire) {
            return;
        }
        self.kill();
        let mut members = HashMap::new();
        loop {
            collect_members(&self.path, &mut members);
            if !populated(&self.path).unwrap_or(true) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // cgroup.events changes when a process exits. PID 1 reaps orphaned
        // grandchildren; wait for their original /proc identities to vanish
        // too before the session releases its permit.
        while members
            .iter()
            .any(|(pid, start)| process_start_time(*pid).as_ref() == Some(start))
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        if !self.cleaned.swap(true, Ordering::AcqRel) {
            let _ = std::fs::remove_dir(&self.path);
        }
    }

    fn cleanup_sync(&self) -> anyhow::Result<()> {
        if self.cleaned.load(Ordering::Acquire) {
            return Ok(());
        }
        kill_wait_remove(&self.path)?;
        self.cleaned.store(true, Ordering::Release);
        Ok(())
    }
}

#[cfg(target_os = "linux")]
impl Drop for LinuxGroup {
    fn drop(&mut self) {
        if !self.cleaned.load(Ordering::Acquire) {
            let _ = std::fs::write(self.path.join("cgroup.kill"), b"1");
        }
        if !self.cleaned.swap(true, Ordering::AcqRel) {
            let _ = std::fs::remove_dir(&self.path);
        }
    }
}

#[cfg(target_os = "linux")]
fn require_controller(path: &Path, controller: &str) -> anyhow::Result<()> {
    let controllers = std::fs::read_to_string(path.join("cgroup.controllers"))
        .with_context(|| format!("reading controllers in {}", path.display()))?;
    if controllers
        .split_whitespace()
        .any(|item| item == controller)
    {
        Ok(())
    } else {
        anyhow::bail!("cgroup v2 {} controller is unavailable", controller)
    }
}

#[cfg(target_os = "linux")]
fn enable_controller(path: &Path, controller: &str) -> anyhow::Result<()> {
    std::fs::write(
        path.join("cgroup.subtree_control"),
        format!("+{controller}"),
    )
    .with_context(|| format!("enabling {controller} below {}", path.display()))?;
    let enabled = std::fs::read_to_string(path.join("cgroup.subtree_control"))?;
    if enabled.split_whitespace().any(|item| item == controller) {
        Ok(())
    } else {
        anyhow::bail!("cgroup v2 {controller} controller did not enable")
    }
}

#[cfg(target_os = "linux")]
fn write_value(path: &Path, value: usize) -> anyhow::Result<()> {
    std::fs::write(path, value.to_string()).with_context(|| format!("writing {}", path.display()))
}

#[cfg(target_os = "linux")]
fn verify_limit(path: &Path, expected: usize) -> anyhow::Result<()> {
    let actual = std::fs::read_to_string(path)
        .with_context(|| format!("reading {}", path.display()))?
        .trim()
        .parse::<usize>()
        .with_context(|| format!("parsing {}", path.display()))?;
    anyhow::ensure!(
        actual == expected,
        "{} is {actual}, wanted {expected}",
        path.display()
    );
    Ok(())
}

#[cfg(target_os = "linux")]
fn populated(path: &Path) -> anyhow::Result<bool> {
    let events = std::fs::read_to_string(path.join("cgroup.events"))?;
    events
        .lines()
        .find_map(|line| line.strip_prefix("populated "))
        .map(|value| value == "1")
        .context("cgroup.events has no populated field")
}

#[cfg(target_os = "linux")]
fn collect_members(path: &Path, members: &mut HashMap<u32, String>) {
    let Ok(pids) = std::fs::read_to_string(path.join("cgroup.procs")) else {
        return;
    };
    for pid in pids.lines().filter_map(|line| line.parse().ok()) {
        if let Some(start) = process_start_time(pid) {
            members.insert(pid, start);
        }
    }
}

#[cfg(target_os = "linux")]
fn process_start_time(pid: u32) -> Option<String> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_name = stat.rsplit_once(") ")?.1;
    // `after_name` starts at field 3 (`state`); starttime is field 22.
    after_name.split_whitespace().nth(19).map(str::to_owned)
}

#[cfg(target_os = "linux")]
fn kill_wait_remove(path: &Path) -> anyhow::Result<()> {
    std::fs::write(path.join("cgroup.kill"), b"1")
        .with_context(|| format!("killing {}", path.display()))?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while populated(path)? {
        anyhow::ensure!(
            Instant::now() < deadline,
            "{} did not empty",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut children = std::fs::read_dir(path)?
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_type().ok()?.is_dir().then_some(entry.path()))
        .collect::<Vec<_>>();
    children.sort();
    for child in children {
        kill_wait_remove(&child)?;
    }
    std::fs::remove_dir(path).with_context(|| format!("removing {}", path.display()))
}

#[cfg(all(test, target_os = "macos"))]
mod macos_tests {
    use std::sync::Arc;

    use super::{Containments, MACOS_UNAVAILABLE};
    use crate::session::{
        BROWSER_SESSION_LIMIT, Control, EXEC_SESSION_LIMIT, Kind, Session, Sessions,
        TERMINAL_SESSION_LIMIT,
    };

    #[test]
    fn production_process_operations_fail_closed_without_accumulating_capacity() {
        let containments = Containments::new(false, 1_000).expect("create containment policy");
        let sessions = Sessions::default();

        // Repeat beyond every persistent quota. Admission must fail before a
        // command exists, and each failed admission must return its permit.
        for (kind, limit, prefix) in [
            (Kind::Exec, EXEC_SESSION_LIMIT, "exec"),
            (Kind::Terminal, TERMINAL_SESSION_LIMIT, "terminal"),
        ] {
            for attempt in 0..=limit {
                let result: Result<(Arc<Session>, ()), String> = sessions.start(
                    &format!("{prefix}-{attempt}"),
                    kind,
                    || -> Result<(Arc<dyn Control>, ()), String> {
                        let _containment = containments.session()?;
                        unreachable!("production macOS cannot create a process containment")
                    },
                );
                assert_eq!(result.err().as_deref(), Some(MACOS_UNAVAILABLE));
            }
        }
        for _ in 0..=BROWSER_SESSION_LIMIT {
            let permit = sessions
                .acquire_browser()
                .expect("browser permit is returned");
            assert_eq!(
                containments.browser().err().as_deref(),
                Some(MACOS_UNAVAILABLE)
            );
            drop(permit);
        }
    }

    #[test]
    fn standalone_test_fixture_is_the_only_uncontained_exception() {
        let containments = Containments::new(true, 1_000).expect("create fixture policy");
        containments.session().expect("fixture session");
        containments.browser().expect("fixture browser");
    }
}
