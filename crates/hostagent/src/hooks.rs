//! A workspace's `[[rebuild]]` hooks and `[[service]]`s (§13.5), run in the
//! machine after every boot: a resume, a restore or rollback (which remounts
//! the workspace on a new branch, so the machine boots again), a move.
//!
//! A `[[rebuild]]` hook runs if its `when` files (lockfiles) aren't what it
//! last ran for in this local layer: the runner notes that in the layer
//! itself, `.dwfs/rebuilt.json` in the workspace root, which the engine
//! keeps local (`dwfs_engine::workspace::RUNNER_DIR`). The local layer is
//! the runner's for its branch, so it, and the note, are gone after a
//! restore (a new branch) or on another host, and the hooks run again
//! there; after a restart on the same branch here they run only if a
//! lockfile changed. Commands wait for the hooks (`Machine::hooks`), so
//! the first one sees what they rebuilt; a hook that fails is logged and
//! runs again at the next boot.
//!
//! Then each `[[service]]` starts in the background as a session of its own
//! in the guest agent, which keeps it after the call that started it ends
//! (a command's leftover processes die with it), logging to
//! `/var/log/anastro/<name>.log` in the guest, and its `ready` check is
//! waited on (logged, not enforced). A boot starts
//! nothing that was running before it, so this is the restart the spec
//! asks for on resume, move and rollback.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anastro_agent_proto::ExecRequest;
use anastro_agent_proto::guest::{GuestEvent, GuestRequest};
use anyhow::Context;
use futures::future::BoxFuture;
use rustix::fs::{AtFlags, Mode, OFlags, openat, renameat};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::guest;
use crate::workspace_file::{self, CONFIG_MAX, NOTES_MAX, WHEN_MAX};

/// Where the notes go, under the workspace root.
pub const NOTES: &str = ".dwfs/rebuilt.json";
/// `[[rebuild]] timeout` when it says none.
const REBUILD_TIMEOUT: Duration = Duration::from_secs(600);
/// How long a service's `ready` check is waited for.
const READY_TIMEOUT: Duration = Duration::from_secs(120);
/// Output kept in the log of a hook that failed.
const TAIL: usize = 2000;

#[derive(Debug, Default, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub rebuild: Vec<Rebuild>,
    #[serde(default)]
    pub service: Vec<Service>,
}

#[derive(Debug, Deserialize)]
pub struct Rebuild {
    pub name: String,
    #[serde(default)]
    pub when: Vec<String>,
    pub run: String,
    #[serde(default)]
    pub timeout: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct Service {
    pub name: String,
    pub run: String,
    #[serde(default)]
    pub ready: Option<Ready>,
}

#[derive(Debug, Deserialize)]
pub struct Ready {
    #[serde(default)]
    pub tcp: Option<u16>,
    #[serde(default)]
    pub http: Option<String>,
}

/// The workspace's hooks and services; none if `.dwfs.toml` is missing or
/// doesn't parse (as the engine does with its rules, §13.5).
pub fn config(workspace: &Path) -> Config {
    let Ok(text) = workspace_file::read_string(workspace, ".dwfs.toml", CONFIG_MAX) else {
        return Config::default();
    };
    match toml::from_str(&text) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(workspace = %workspace.display(), error = %e, "reading .dwfs.toml's [[rebuild]]s and [[service]]s");
            Config::default()
        }
    }
}

/// `10m`, `30s`, `1h`, `90` (seconds).
pub fn duration(s: &str) -> Option<Duration> {
    let s = s.trim();
    let split = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let n: u64 = s[..split].parse().ok()?;
    let unit = match s[split..].trim() {
        "" | "s" => 1,
        "m" => 60,
        "h" => 3600,
        _ => return None,
    };
    Some(Duration::from_secs(n.checked_mul(unit)?))
}

/// A hash of the `when` files' names and contents; a missing one counts as
/// missing.
pub fn fingerprint(workspace: &Path, when: &[String]) -> String {
    let mut h = Sha256::new();
    let workspace = workspace_file::open_workspace(workspace).ok();
    for w in when {
        h.update((w.len() as u64).to_be_bytes());
        h.update(w.as_bytes());
        let contents = workspace
            .as_ref()
            .and_then(|workspace| workspace_file::read_at(workspace, w, WHEN_MAX).ok());
        match contents {
            Some(b) => {
                h.update([1]);
                h.update((b.len() as u64).to_be_bytes());
                h.update(&b);
            }
            None => h.update([0]),
        }
    }
    data_encoding::HEXLOWER.encode(&h.finalize())
}

fn notes(workspace: &Path) -> BTreeMap<String, String> {
    workspace_file::read(workspace, NOTES, NOTES_MAX)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_notes(workspace: &Path, notes: &BTreeMap<String, String>) -> anyhow::Result<()> {
    let root = workspace_file::open_workspace(workspace)?;
    match rustix::fs::mkdirat(&root, ".dwfs", Mode::RWXU) {
        Ok(()) | Err(rustix::io::Errno::EXIST) => {}
        Err(error) => return Err(error.into()),
    }
    let dwfs = openat(
        &root,
        ".dwfs",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )?;
    let contents = serde_json::to_vec_pretty(notes)?;
    let tmp_name = format!(".rebuilt.json.{}.tmp", uuid::Uuid::new_v4().simple());
    let tmp = openat(
        &dwfs,
        tmp_name.as_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::RUSR | Mode::WUSR,
    )?;
    let mut file = std::fs::File::from(tmp);
    let result = file
        .write_all(&contents)
        .and_then(|()| file.sync_all())
        .map_err(anyhow::Error::from)
        .and_then(|()| {
            renameat(&dwfs, tmp_name.as_str(), &dwfs, "rebuilt.json").map_err(anyhow::Error::from)
        });
    if result.is_err() {
        let _ = rustix::fs::unlinkat(&dwfs, tmp_name.as_str(), AtFlags::empty());
    }
    result
}

/// What a command in the machine did.
#[derive(Debug, Clone, Default)]
pub struct Ran {
    pub code: Option<i32>,
    pub output: String,
}

/// Runs commands in the machine: the guest agent, or a stand-in.
pub trait Shell: Send + Sync {
    fn run<'a>(&'a self, command: &'a str, timeout: Duration)
    -> BoxFuture<'a, anyhow::Result<Ran>>;
    /// Start `command` and leave it running, for as long as it runs.
    fn start<'a>(&'a self, command: &'a str) -> BoxFuture<'a, anyhow::Result<()>>;
}

/// The guest agent's `exec`, with the machine's environment (its spec's,
/// then its secrets', as a command gets them).
pub struct GuestShell {
    pub vsock: PathBuf,
    pub env: BTreeMap<String, String>,
}

impl Shell for GuestShell {
    fn run<'a>(
        &'a self,
        command: &'a str,
        timeout: Duration,
    ) -> BoxFuture<'a, anyhow::Result<Ran>> {
        Box::pin(async move {
            let run = async {
                let mut stream = guest::connect(&self.vsock).await?;
                let req = ExecRequest {
                    command: command.into(),
                    env: self.env.clone(),
                    cwd: None,
                    timeout_secs: Some(timeout.as_secs().max(1)),
                    session: None,
                };
                guest::send_request(&mut stream, &GuestRequest::Exec(req)).await?;
                let mut out = Ran::default();
                loop {
                    match guest::recv::<_, GuestEvent>(&mut stream).await? {
                        Some(GuestEvent::Exec(anastro_agent_proto::ExecEvent::Stdout { data }))
                        | Some(GuestEvent::Exec(anastro_agent_proto::ExecEvent::Stderr { data })) =>
                        {
                            out.output.push_str(&data);
                            if out.output.len() > 4 * TAIL {
                                out.output.drain(..out.output.len() - TAIL);
                            }
                        }
                        Some(GuestEvent::Exec(anastro_agent_proto::ExecEvent::Exit {
                            code,
                            ..
                        })) => {
                            out.code = code;
                            return Ok(out);
                        }
                        Some(GuestEvent::Exec(anastro_agent_proto::ExecEvent::Error {
                            message,
                        })) => {
                            out.output.push_str(&message);
                        }
                        Some(GuestEvent::Error { message }) => anyhow::bail!("{message}"),
                        Some(_) => {}
                        None => anyhow::bail!("the guest agent hung up"),
                    }
                }
            };
            tokio::time::timeout(timeout + Duration::from_secs(30), run)
                .await
                .context("timed out")?
        })
    }

    /// A session the guest keeps, so it outlives this call. A guest without
    /// sessions predates process containment, and a command's background
    /// job outlives it there.
    fn start<'a>(&'a self, command: &'a str) -> BoxFuture<'a, anyhow::Result<()>> {
        Box::pin(async move {
            if !guest::sessions(&self.vsock).await {
                let bg = format!(
                    "nohup bash -c {} >/dev/null 2>&1 </dev/null &",
                    quote(command)
                );
                return match self.run(&bg, Duration::from_secs(30)).await? {
                    Ran { code: Some(0), .. } => Ok(()),
                    Ran { code, output } => anyhow::bail!("exited {code:?}: {}", tail(&output)),
                };
            }
            let start = async {
                let mut stream = guest::connect(&self.vsock).await?;
                let req = ExecRequest {
                    command: command.into(),
                    env: self.env.clone(),
                    cwd: None,
                    timeout_secs: None,
                    session: Some(format!("service-{}", uuid::Uuid::new_v4())),
                };
                guest::send_request(&mut stream, &GuestRequest::Exec(req)).await?;
                match guest::recv::<_, GuestEvent>(&mut stream).await? {
                    Some(GuestEvent::Attached { .. }) => Ok(()),
                    Some(GuestEvent::Exec(anastro_agent_proto::ExecEvent::Error { message }))
                    | Some(GuestEvent::Error { message }) => anyhow::bail!("{message}"),
                    other => anyhow::bail!("the guest agent answered {other:?}"),
                }
            };
            tokio::time::timeout(Duration::from_secs(30), start)
                .await
                .context("timed out")?
        })
    }
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// A name for a log file.
fn file_name(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The supervisor lives in the VM and survives a host-agent restart. Every
/// exit, including success, restarts the service. Backoff bounds crash loops;
/// a run lasting a minute resets it. TERM/INT stop its child before exiting.
fn service_supervisor(run: &str) -> String {
    format!(
        "delay=1; child=; trap 'trap - TERM INT; [ -z \"$child\" ] || kill -TERM \"$child\" 2>/dev/null; wait; exit 0' TERM INT; \
         while :; do started=$SECONDS; bash -lc {} & child=$!; wait \"$child\"; child=; \
         [ $((SECONDS-started)) -lt 60 ] || delay=1; sleep \"$delay\" & child=$!; wait \"$child\"; child=; \
         [ \"$delay\" -ge 30 ] || delay=$((delay*2)); [ \"$delay\" -le 30 ] || delay=30; done",
        quote(run)
    )
}

/// What a boot's hooks did, for the log and tests.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub rebuilt: Vec<String>,
    /// Their `when` files are as they were the last time they ran here.
    pub unchanged: Vec<String>,
    pub failed: Vec<String>,
    pub started: Vec<String>,
    pub ready: Vec<String>,
}

fn tail(s: &str) -> &str {
    let mut from = s.len().saturating_sub(TAIL);
    while !s.is_char_boundary(from) {
        from += 1;
    }
    &s[from..]
}

/// Run the workspace's hooks, then start its services. `rebuilt` is called
/// once the hooks are done, before the services start.
pub async fn run(workspace: &Path, shell: &dyn Shell, rebuilt: impl FnOnce()) -> Report {
    run_inner(workspace, None, shell, rebuilt).await
}

pub async fn run_remote(socket: &Path, shell: &dyn Shell, rebuilt: impl FnOnce()) -> Report {
    run_inner(
        Path::new("/Users/anastro/workspace"),
        Some(socket),
        shell,
        rebuilt,
    )
    .await
}

async fn run_inner(
    workspace: &Path,
    remote: Option<&Path>,
    shell: &dyn Shell,
    rebuilt: impl FnOnce(),
) -> Report {
    let cfg = match remote {
        Some(socket) => guest::workspace_read(socket, ".dwfs.toml", CONFIG_MAX)
            .await
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
            .and_then(|s| toml::from_str(&s).ok())
            .unwrap_or_default(),
        None => config(workspace),
    };
    let mut report = Report::default();
    let mut done = match remote {
        Some(socket) => guest::workspace_read(socket, NOTES, NOTES_MAX)
            .await
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default(),
        None => notes(workspace),
    };
    for r in &cfg.rebuild {
        let fp = match remote {
            Some(socket) => {
                let mut h = Sha256::new();
                for w in &r.when {
                    h.update((w.len() as u64).to_be_bytes());
                    h.update(w.as_bytes());
                    match guest::workspace_read(socket, w, WHEN_MAX).await {
                        Ok(b) => {
                            h.update([1]);
                            h.update((b.len() as u64).to_be_bytes());
                            h.update(&b);
                        }
                        Err(_) => h.update([0]),
                    }
                }
                data_encoding::HEXLOWER.encode(&h.finalize())
            }
            None => fingerprint(workspace, &r.when),
        };
        if done.get(&r.name) == Some(&fp) {
            report.unchanged.push(r.name.clone());
            continue;
        }
        let timeout = match r.timeout.as_deref().map(|t| (t, duration(t))) {
            None => REBUILD_TIMEOUT,
            Some((_, Some(d))) => d,
            Some((t, None)) => {
                tracing::warn!(
                    hook = r.name,
                    timeout = t,
                    "a [[rebuild]] timeout that doesn't parse; using 10m"
                );
                REBUILD_TIMEOUT
            }
        };
        tracing::info!(hook = r.name, "running a [[rebuild]] hook");
        match shell.run(&r.run, timeout).await {
            Ok(Ran { code: Some(0), .. }) => {
                done.insert(r.name.clone(), fp);
                let saved = match remote {
                    Some(socket) => {
                        guest::workspace_write(
                            socket,
                            NOTES,
                            0o600,
                            &serde_json::to_string(&done).expect("notes serialize"),
                        )
                        .await
                    }
                    None => save_notes(workspace, &done),
                };
                if let Err(e) = saved {
                    tracing::warn!(error = format!("{e:#}"), "noting a [[rebuild]] hook ran");
                }
                report.rebuilt.push(r.name.clone());
            }
            Ok(Ran { code, output }) => {
                tracing::error!(
                    hook = r.name,
                    ?code,
                    output = tail(&output),
                    "a [[rebuild]] hook failed"
                );
                report.failed.push(r.name.clone());
            }
            Err(e) => {
                tracing::error!(
                    hook = r.name,
                    error = format!("{e:#}"),
                    "a [[rebuild]] hook failed"
                );
                report.failed.push(r.name.clone());
            }
        }
    }
    rebuilt();

    for s in &cfg.service {
        let log_dir = if remote.is_some() {
            "/Users/anastro/Library/Logs/anastro"
        } else {
            "/var/log/anastro"
        };
        let log = format!("{log_dir}/{}.log", file_name(&s.name));
        let start = format!(
            "mkdir -p {log_dir} && exec bash -c {} >>{log} 2>&1 </dev/null",
            quote(&service_supervisor(&s.run))
        );
        match shell.start(&start).await {
            Ok(()) => {
                tracing::info!(service = s.name, log, "started a [[service]]");
                report.started.push(s.name.clone());
            }
            Err(e) => {
                tracing::error!(
                    service = s.name,
                    error = format!("{e:#}"),
                    "starting a [[service]]"
                );
                continue;
            }
        }
        let check = match &s.ready {
            Some(Ready {
                tcp: Some(port), ..
            }) => {
                format!("(exec 3<>/dev/tcp/127.0.0.1/{port}) 2>/dev/null")
            }
            Some(Ready {
                http: Some(url), ..
            }) => {
                format!("curl -fsS -o /dev/null --max-time 2 {}", quote(url))
            }
            _ => continue,
        };
        let secs = READY_TIMEOUT.as_secs();
        let wait = format!("for _ in $(seq {secs}); do {check} && exit 0; sleep 1; done; exit 1");
        match shell
            .run(&wait, READY_TIMEOUT + Duration::from_secs(10))
            .await
        {
            Ok(Ran { code: Some(0), .. }) => {
                tracing::info!(service = s.name, "a [[service]] is ready");
                report.ready.push(s.name.clone());
            }
            other => {
                tracing::warn!(service = s.name, result = ?other.map(|r| r.code), "a [[service]] isn't ready")
            }
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    const HOOK_CONFIG: &str = r#"
[[rebuild]]
name = "deps"
run = "npm ci"
"#;

    #[cfg(unix)]
    fn make_fifo(path: &Path) {
        let status = std::process::Command::new("mkfifo")
            .arg(path)
            .status()
            .expect("running mkfifo");
        assert!(status.success());
    }

    #[cfg(unix)]
    #[test]
    fn config_rejects_symlinks_non_regular_files_and_oversized_files() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("workspace");
        let outside = dir.path().join("outside.toml");
        std::fs::create_dir(&ws).unwrap();
        std::fs::write(&outside, HOOK_CONFIG).unwrap();

        let input = ws.join(".dwfs.toml");
        symlink(&outside, &input).unwrap();
        assert!(config(&ws).rebuild.is_empty());

        std::fs::remove_file(&input).unwrap();
        std::fs::create_dir(&input).unwrap();
        assert!(config(&ws).rebuild.is_empty());

        std::fs::remove_dir(&input).unwrap();
        make_fifo(&input);
        let (sent, received) = std::sync::mpsc::channel();
        let workspace = ws.clone();
        let reader = std::thread::spawn(move || sent.send(config(&workspace).rebuild.is_empty()));
        assert!(
            received.recv_timeout(Duration::from_secs(1)).unwrap(),
            "a FIFO must be rejected without waiting for a writer"
        );
        reader.join().unwrap().unwrap();

        std::fs::remove_file(&input).unwrap();
        let file = std::fs::File::create(&input).unwrap();
        file.set_len(CONFIG_MAX as u64 + 1).unwrap();
        assert!(config(&ws).rebuild.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn save_notes_rejects_a_symlinked_parent() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("workspace");
        let outside = dir.path().join("outside");
        std::fs::create_dir(&ws).unwrap();
        std::fs::create_dir(&outside).unwrap();
        symlink(&outside, ws.join(".dwfs")).unwrap();
        let map = BTreeMap::from([("hook".to_owned(), "fingerprint".to_owned())]);
        assert!(save_notes(&ws, &map).is_err());
        assert!(!outside.join("rebuilt.json").exists());
    }

    #[cfg(unix)]
    #[test]
    fn save_notes_replaces_files_without_following_final_symlinks() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("workspace");
        let outside = dir.path().join("outside");
        std::fs::create_dir(&ws).unwrap();
        std::fs::create_dir(&outside).unwrap();
        std::fs::create_dir(ws.join(".dwfs")).unwrap();
        let secret = outside.join("secret");
        std::fs::write(&secret, "host secret").unwrap();

        symlink(&secret, ws.join(".dwfs/.rebuilt.json.tmp")).unwrap();
        symlink(&secret, ws.join(".dwfs/rebuilt.json")).unwrap();
        let map = BTreeMap::from([("hook".to_owned(), "fingerprint".to_owned())]);
        save_notes(&ws, &map).unwrap();

        assert_eq!(std::fs::read_to_string(&secret).unwrap(), "host secret");
        assert!(ws.join(".dwfs/.rebuilt.json.tmp").is_symlink());
        assert!(!ws.join(".dwfs/rebuilt.json").is_symlink());
        assert_eq!(notes(&ws), map);
    }

    #[cfg(unix)]
    #[test]
    fn fingerprint_treats_parent_and_final_symlinks_as_missing() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("workspace");
        let outside = dir.path().join("outside");
        std::fs::create_dir(&ws).unwrap();
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("secret"), "host secret").unwrap();

        let parent_path = "linked/secret".to_owned();
        symlink(&outside, ws.join("linked")).unwrap();
        let symlinked_parent = fingerprint(&ws, std::slice::from_ref(&parent_path));
        std::fs::remove_file(ws.join("linked")).unwrap();
        assert_eq!(
            symlinked_parent,
            fingerprint(&ws, std::slice::from_ref(&parent_path))
        );

        let final_path = "secret".to_owned();
        symlink(outside.join("secret"), ws.join(&final_path)).unwrap();
        let symlinked_file = fingerprint(&ws, std::slice::from_ref(&final_path));
        std::fs::remove_file(ws.join(&final_path)).unwrap();
        assert_eq!(
            symlinked_file,
            fingerprint(&ws, std::slice::from_ref(&final_path))
        );

        let traversal = "../outside/secret".to_owned();
        let before = fingerprint(&ws, std::slice::from_ref(&traversal));
        std::fs::write(outside.join("secret"), "changed host secret").unwrap();
        assert_eq!(before, fingerprint(&ws, std::slice::from_ref(&traversal)));
    }

    #[cfg(unix)]
    #[test]
    fn fingerprint_treats_fifo_non_regular_and_oversized_inputs_as_missing() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path();
        let when = ["input".to_owned()];
        let missing = fingerprint(ws, &when);

        make_fifo(&ws.join("input"));
        let (sent, received) = std::sync::mpsc::channel();
        let workspace = ws.to_owned();
        let input = when.clone();
        let reader = std::thread::spawn(move || sent.send(fingerprint(&workspace, &input)));
        assert_eq!(
            received.recv_timeout(Duration::from_secs(1)).unwrap(),
            missing,
            "a FIFO must be rejected without waiting for a writer"
        );
        reader.join().unwrap().unwrap();

        std::fs::remove_file(ws.join("input")).unwrap();
        std::fs::create_dir(ws.join("input")).unwrap();
        assert_eq!(fingerprint(ws, &when), missing);

        std::fs::remove_dir(ws.join("input")).unwrap();
        let file = std::fs::File::create(ws.join("input")).unwrap();
        file.set_len(WHEN_MAX as u64 + 1).unwrap();
        assert_eq!(fingerprint(ws, &when), missing);
    }

    /// Records what it's asked to run; `fail` fails.
    #[derive(Default)]
    struct Fake(Mutex<Vec<String>>);

    impl Shell for Fake {
        fn run<'a>(&'a self, command: &'a str, _: Duration) -> BoxFuture<'a, anyhow::Result<Ran>> {
            self.0.lock().unwrap().push(command.into());
            let code = if command.contains("fail") { 1 } else { 0 };
            Box::pin(async move {
                Ok(Ran {
                    code: Some(code),
                    output: String::new(),
                })
            })
        }

        fn start<'a>(&'a self, command: &'a str) -> BoxFuture<'a, anyhow::Result<()>> {
            self.0.lock().unwrap().push(format!("start {command}"));
            Box::pin(async { Ok(()) })
        }
    }

    #[tokio::test]
    async fn rebuilds_when_lockfiles_change_then_starts_services() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path();
        std::fs::write(
            ws.join(".dwfs.toml"),
            r#"
format = 1
[[rebuild]]
name = "deps"
when = ["package-lock.json", "pnpm-lock.yaml"]
run  = "npm ci"
timeout = "2m"

[[rebuild]]
name = "broken"
run  = "fail please"

[[service]]
name  = "web"
run   = "npm run dev -- --port 3000"
ready = { tcp = 3000 }

[[service]]
name = "worker's"
run  = "node worker.js"

[[secret]]
name = "x"
env  = "X"
"#,
        )
        .unwrap();
        std::fs::write(ws.join("package-lock.json"), "{}").unwrap();

        let shell = Fake::default();
        let mut called = false;
        let r = run(ws, &shell, || called = true).await;
        assert!(called);
        assert_eq!(r.rebuilt, ["deps"]);
        assert_eq!(r.failed, ["broken"]);
        assert_eq!(r.started, ["web", "worker's"]);
        assert_eq!(r.ready, ["web"]);
        let ran = shell.0.lock().unwrap().clone();
        assert_eq!(ran[0], "npm ci");
        assert!(ran[2].starts_with("start "), "{}", ran[2]);
        assert!(ran[2].contains("npm run dev -- --port 3000"));
        assert!(ran[2].contains("/var/log/anastro/web.log"));
        assert!(ran[3].contains("/dev/tcp/127.0.0.1/3000"), "{}", ran[3]);
        assert!(ran[4].contains("node worker.js"));
        assert!(ran[4].contains("/var/log/anastro/worker_s.log"));

        // The next boot on the same local layer: only what changed, and what
        // failed.
        let shell = Fake::default();
        let r = run(ws, &shell, || {}).await;
        assert_eq!(
            (r.rebuilt.len(), r.unchanged.as_slice()),
            (0, ["deps".to_string()].as_slice())
        );
        assert_eq!(r.failed, ["broken"]);
        std::fs::write(ws.join("pnpm-lock.yaml"), "lock").unwrap();
        let r = run(ws, &Fake::default(), || {}).await;
        assert_eq!(r.rebuilt, ["deps"]);
        // A fresh local layer (a restore's new branch) has no notes.
        std::fs::remove_dir_all(ws.join(".dwfs")).unwrap();
        let r = run(ws, &Fake::default(), || {}).await;
        assert_eq!(r.rebuilt, ["deps"]);

        // No .dwfs.toml, or one that doesn't parse: nothing to do.
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(
            run(empty.path(), &Fake::default(), || {}).await,
            Report::default()
        );
        std::fs::write(empty.path().join(".dwfs.toml"), "[[rebuild]]\nname = 1").unwrap();
        assert_eq!(
            run(empty.path(), &Fake::default(), || {}).await,
            Report::default()
        );
    }

    #[tokio::test]
    async fn remote_reads_wire_config_notes_and_hook_input_limits() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let socket = dir.path().join("guest.sock");
        let guest = crate::guest::fake::serve_direct(&socket, || {});
        let workspace = crate::guest::fake::workspace(&socket);
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(
            workspace.join(".dwfs.toml"),
            "format = 1\n[[rebuild]]\nname = \"deps\"\nwhen = [\"lock\"]\nrun = \"true\"\n",
        )
        .unwrap();
        std::fs::write(workspace.join("lock"), b"locked").unwrap();

        let report = run_remote(&socket, &Fake::default(), || {}).await;
        assert_eq!(report.rebuilt, ["deps"]);
        assert_eq!(
            crate::guest::fake::workspace_reads(&socket),
            [
                (".dwfs.toml".to_owned(), CONFIG_MAX as u64),
                (NOTES.to_owned(), NOTES_MAX as u64),
                ("lock".to_owned(), WHEN_MAX as u64),
            ]
        );
        guest.abort();
    }

    #[tokio::test]
    async fn supervisor_restarts_successful_and_failed_services_and_stops() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("runs");
        let quoted = quote(file.to_str().unwrap());
        let run = format!("echo run >> {quoted}; [ $(wc -l < {quoted}) -ne 1 ]");
        let mut child = tokio::process::Command::new("bash")
            .args(["-c", &service_supervisor(&run)])
            .spawn()
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        loop {
            let runs = std::fs::read_to_string(&file).unwrap_or_default();
            if runs.lines().count() >= 3 {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "service did not restart"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let status = tokio::process::Command::new("kill")
            .arg("-TERM")
            .arg(child.id().unwrap().to_string())
            .status()
            .await
            .unwrap();
        assert!(status.success());
        assert!(
            tokio::time::timeout(Duration::from_secs(3), child.wait())
                .await
                .unwrap()
                .unwrap()
                .success()
        );
    }

    #[test]
    fn durations() {
        assert_eq!(duration("10m"), Some(Duration::from_secs(600)));
        assert_eq!(duration("30s"), Some(Duration::from_secs(30)));
        assert_eq!(duration("2h"), Some(Duration::from_secs(7200)));
        assert_eq!(duration("45"), Some(Duration::from_secs(45)));
        assert_eq!(duration("soon"), None);
        assert_eq!(duration("5d"), None);
    }

    #[test]
    fn quoting() {
        assert_eq!(quote("it's"), r"'it'\''s'");
    }
}
