//! The agent outside a VM (`anastro-guest --listen <socket>`): exec, signals,
//! timeouts and terminals, on Linux and macOS. `just kvm-test` checks the same and the
//! rest (vsock, the image's init, the workspace, sync, shutdown) in a guest.
#![cfg(unix)]

use std::collections::BTreeMap;
#[cfg(target_os = "linux")]
use std::path::Path;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anastro_agent_proto::guest::{
    GuestEvent, GuestRequest, GuestRequestHeader, GuestRequestKind, MAX_FRAME, REQUEST_HEADER_LEN,
    SESSION_ID_MAX, write_request,
};
use anastro_agent_proto::{ExecEvent, ExecRequest, WriteFile};
#[cfg(target_os = "linux")]
use anastro_guest::containment::SESSION_PROCESS_LIMIT;
use anastro_guest::session::{EXEC_SESSION_LIMIT, RETAINED_OUTPUT_LIMIT, SESSION_ID_LIMIT};
use anastro_guest::testvm::{Conn, ExecResult};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::process::Child;
use tokio::time::{sleep, timeout};

struct Agent {
    _child: Child,
    socket: PathBuf,
    _dir: TempDir,
}

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Agent {
    async fn start(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("anastro-guest-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("agent.sock");
        let workspace = dir.join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let child = tokio::process::Command::new(env!("CARGO_BIN_EXE_anastro-guest"))
            .arg("--listen")
            .arg(&socket)
            .arg("--test-workspace")
            .arg(&workspace)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        // The socket file appears at bind, before the agent listens.
        while UnixStream::connect(&socket).await.is_err() {
            sleep(Duration::from_millis(10)).await;
        }
        Self {
            _child: child,
            socket,
            _dir: TempDir(dir),
        }
    }

    async fn request(&self, req: &GuestRequest) -> Conn {
        let mut s = UnixStream::connect(&self.socket).await.unwrap();
        write_request(&mut s, req).await.unwrap();
        let (r, w) = tokio::io::split(s);
        Conn { r, w }
    }

    async fn exec(&self, command: &str, f: impl FnOnce(&mut ExecRequest)) -> ExecResult {
        let mut req = ExecRequest {
            command: command.into(),
            env: BTreeMap::new(),
            cwd: None,
            timeout_secs: None,
            session: None,
        };
        f(&mut req);
        let mut c = self.request(&GuestRequest::Exec(req)).await;
        timeout(Duration::from_secs(10), c.exec_result())
            .await
            .unwrap()
            .unwrap()
    }

    async fn shutdown(&mut self) {
        let mut shutdown = self.request(&GuestRequest::Shutdown).await;
        assert!(matches!(next(&mut shutdown).await, GuestEvent::Done));
        let status = timeout(Duration::from_secs(5), self._child.wait())
            .await
            .expect("shutdown exits the standalone guest agent")
            .expect("wait for guest agent");
        assert!(status.success(), "guest agent exits successfully: {status}");
    }
}

#[cfg(target_os = "macos")]
fn rss_kib(pid: u32) -> Option<u64> {
    let output = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    String::from_utf8(output.stdout).ok()?.trim().parse().ok()
}

#[cfg(target_os = "linux")]
fn rss_kib(pid: u32) -> Option<u64> {
    std::fs::read_to_string(format!("/proc/{pid}/status"))
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn rss_kib(_pid: u32) -> Option<u64> {
    None
}

#[tokio::test]
async fn ping() {
    let a = Agent::start("ping").await;
    let ev = a.request(&GuestRequest::Ping).await.recv().await.unwrap();
    assert!(matches!(ev, Some(GuestEvent::Ready { .. })), "{ev:?}");
}

#[tokio::test]
async fn stalled_partial_headers_cannot_take_management_ingress() {
    const STALLED: usize = 16;
    const MANAGEMENT_BOUND: Duration = Duration::from_millis(750);

    let mut a = Agent::start("ph-management").await;
    let header = GuestRequestHeader::new(GuestRequestKind::WorkspaceWrite, MAX_FRAME)
        .unwrap()
        .encode();
    let mut stalled = Vec::with_capacity(STALLED);
    for _ in 0..STALLED {
        let mut stream = UnixStream::connect(&a.socket).await.unwrap();
        stream
            .write_all(&header[..REQUEST_HEADER_LEN - 1])
            .await
            .unwrap();
        stalled.push(stream);
    }
    sleep(Duration::from_millis(50)).await;

    let started = Instant::now();
    let ping_request = GuestRequest::Ping;
    let close_request = GuestRequest::Close {
        session: "not-running".into(),
    };
    let control_request = GuestRequest::Signal { signal: 18 };
    let (mut ping, mut close, mut control) = tokio::join!(
        a.request(&ping_request),
        a.request(&close_request),
        a.request(&control_request),
    );
    let (ping, close, control) = timeout(MANAGEMENT_BOUND, async {
        tokio::join!(next(&mut ping), next(&mut close), next(&mut control))
    })
    .await
    .expect("management requests do not wait for partial-header deadlines");
    assert!(matches!(ping, GuestEvent::Ready { .. }));
    assert!(matches!(
        close,
        GuestEvent::Error { message } if message == "session not found"
    ));
    assert!(matches!(control, GuestEvent::Done));
    assert!(started.elapsed() < MANAGEMENT_BOUND);

    for stream in &mut stalled {
        assert!(matches!(
            timeout(Duration::from_secs(2), anastro_agent_proto::guest::read_frame(stream))
                .await
                .expect("the absolute header deadline fires")
                .expect("read timeout response"),
            Some(GuestEvent::Error { message }) if message.contains("header timed out")
        ));
    }
    drop(stalled);

    let mut shutdown = a.request(&GuestRequest::Shutdown).await;
    assert!(matches!(next(&mut shutdown).await, GuestEvent::Done));
    let status = timeout(Duration::from_secs(5), a._child.wait())
        .await
        .expect("shutdown exits the guest")
        .expect("wait for guest");
    assert!(status.success());
}

#[tokio::test]
async fn partial_header_disconnect_releases_the_full_peer_budget() {
    const PEER_LIMIT: usize = 32;

    let mut a = Agent::start("ph-disconnect").await;
    let header = GuestRequestHeader::new(GuestRequestKind::WorkspaceWrite, MAX_FRAME)
        .unwrap()
        .encode();
    for round in 0..2 {
        let mut stalled = Vec::with_capacity(PEER_LIMIT);
        for _ in 0..PEER_LIMIT {
            let mut stream = UnixStream::connect(&a.socket).await.unwrap();
            stream
                .write_all(&header[..REQUEST_HEADER_LEN - 1])
                .await
                .unwrap();
            stalled.push(stream);
        }
        sleep(Duration::from_millis(50)).await;
        for stream in &stalled {
            let mut byte = [0];
            assert!(
                matches!(stream.try_read(&mut byte), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock),
                "round {round}: every connection remains admitted"
            );
        }
        drop(stalled);
        sleep(Duration::from_millis(50)).await;
    }

    let mut ping = a.request(&GuestRequest::Ping).await;
    assert!(matches!(next(&mut ping).await, GuestEvent::Ready { .. }));
    let mut shutdown = a.request(&GuestRequest::Shutdown).await;
    assert!(matches!(next(&mut shutdown).await, GuestEvent::Done));
    let status = timeout(Duration::from_secs(5), a._child.wait())
        .await
        .expect("shutdown exits the guest")
        .expect("wait for guest");
    assert!(status.success());
}

#[tokio::test]
async fn unread_close_flood_keeps_management_responsive_and_memory_bounded() {
    const CLIENTS: usize = 64;
    const RSS_GROWTH_LIMIT_KIB: u64 = 32 << 10;

    let mut a = Agent::start("close-backpressure").await;
    let pid = a._child.id().expect("guest agent is running");
    let baseline = rss_kib(pid);
    let session = "s".repeat(SESSION_ID_MAX);
    let mut unread = Vec::with_capacity(CLIENTS);
    for _ in 0..CLIENTS {
        unread.push(
            a.request(&GuestRequest::Close {
                session: session.clone(),
            })
            .await,
        );
    }
    sleep(Duration::from_millis(100)).await;
    let peak = rss_kib(pid);
    if let (Some(before), Some(after)) = (baseline, peak) {
        assert!(
            after.saturating_sub(before) <= RSS_GROWTH_LIMIT_KIB,
            "unread Close responses grew RSS from {before} KiB to {after} KiB"
        );
    }

    let management_started = std::time::Instant::now();
    let (mut ping, mut signal, mut sync) = tokio::join!(
        a.request(&GuestRequest::Ping),
        a.request(&GuestRequest::Signal { signal: 18 }),
        a.request(&GuestRequest::Sync),
    );
    let (ping, signal, sync) = tokio::join!(
        timeout(Duration::from_secs(1), ping.recv()),
        timeout(Duration::from_secs(1), signal.recv()),
        timeout(Duration::from_secs(1), sync.recv()),
    );
    assert!(matches!(
        ping.unwrap().unwrap(),
        Some(GuestEvent::Ready { .. })
    ));
    assert!(matches!(signal.unwrap().unwrap(), Some(GuestEvent::Done)));
    assert!(matches!(sync.unwrap().unwrap(), Some(GuestEvent::Done)));
    let management_elapsed = management_started.elapsed();
    eprintln!(
        "close flood: RSS {baseline:?} -> {peak:?} KiB; Ping/Signal/Sync in {management_elapsed:?}"
    );

    drop(unread);
    let mut recovered = a.request(&GuestRequest::Ping).await;
    assert!(matches!(
        timeout(Duration::from_secs(1), recovered.recv())
            .await
            .unwrap()
            .unwrap(),
        Some(GuestEvent::Ready { .. })
    ));

    let mut shutdown = a.request(&GuestRequest::Shutdown).await;
    assert!(matches!(
        timeout(Duration::from_secs(1), shutdown.recv())
            .await
            .unwrap()
            .unwrap(),
        Some(GuestEvent::Done)
    ));
    let status = timeout(Duration::from_secs(5), a._child.wait())
        .await
        .expect("shutdown exits the guest")
        .expect("wait for guest");
    assert!(status.success());
}

#[tokio::test]
async fn oversized_identifiers_and_paths_are_not_reflected_in_errors() {
    let a = Agent::start("bounded-errors").await;
    let secret = "SECRET_DO_NOT_REFLECT";
    let mut close = a
        .request(&GuestRequest::Close {
            session: format!("{}{secret}", "x".repeat(32 << 10)),
        })
        .await;
    let close = next(&mut close).await;
    assert!(matches!(
        close,
        GuestEvent::Error { ref message } if message == "session identifier is too long"
    ));
    assert!(!format!("{close:?}").contains(secret));

    let mut path = a
        .request(&GuestRequest::WorkspaceRemove {
            path: format!("../../private/{secret}"),
        })
        .await;
    let path = next(&mut path).await;
    assert!(matches!(path, GuestEvent::Error { .. }));
    assert!(!format!("{path:?}").contains(secret));
    assert!(!format!("{path:?}").contains("../../private"));
}

#[tokio::test]
async fn detached_output_session_attack_is_bounded_and_management_recovers_capacity() {
    const ATTEMPTS: usize = 96;

    let mut a = Agent::start("session-limits").await;
    let agent_pid = a._child.id().expect("guest agent is running");
    let baseline_rss = rss_kib(agent_pid).expect("read baseline agent RSS");
    for invalid in [
        "".to_owned(),
        "ambiguous/name".to_owned(),
        "x".repeat(SESSION_ID_LIMIT + 1),
    ] {
        let mut connection = a
            .request(&GuestRequest::Exec(ExecRequest {
                command: "exit 99".into(),
                env: BTreeMap::new(),
                cwd: None,
                timeout_secs: None,
                session: Some(invalid),
            }))
            .await;
        let event = next(&mut connection).await;
        assert!(
            matches!(
            event,
            GuestEvent::Exec(ExecEvent::Error { ref message })
                if message == "invalid session identifier"
            ),
            "unexpected invalid-session response: {event:?}"
        );
    }
    let mut oversized = a
        .request(&GuestRequest::Exec(ExecRequest {
            command: "exit 99".into(),
            env: BTreeMap::new(),
            cwd: None,
            timeout_secs: None,
            session: Some("x".repeat(SESSION_ID_MAX + 1)),
        }))
        .await;
    assert!(matches!(
        next(&mut oversized).await,
        GuestEvent::Error { message } if message == "session identifier is too long"
    ));
    assert_eq!(direct_children(agent_pid).await, 0);

    let mut admitted = 0;
    let mut rejected = 0;
    for index in 0..ATTEMPTS {
        let mut connection = a
            .request(&GuestRequest::Exec(ExecRequest {
                // More than the 32 MiB aggregate quota across the admitted
                // sessions, followed by a long-lived direct child.
                command: "head -c 1572864 /dev/zero | tr '\\0' x; exec sleep 100".into(),
                env: BTreeMap::new(),
                cwd: None,
                timeout_secs: None,
                session: Some(format!("detached-{index}")),
            }))
            .await;
        match next(&mut connection).await {
            GuestEvent::Attached { .. } => admitted += 1,
            GuestEvent::Exec(ExecEvent::Error { message })
                if message == "guest persistent session limit reached; retry later" =>
            {
                rejected += 1
            }
            other => panic!("unexpected admission response: {other:?}"),
        }
        // Read Attached, then disconnect. The session permit belongs to the
        // child lifetime, not this connection.
        drop(connection);
    }
    assert_eq!(admitted, EXEC_SESSION_LIMIT);
    assert_eq!(rejected, ATTEMPTS - EXEC_SESSION_LIMIT);

    let mut duplicate = a
        .request(&GuestRequest::Exec(ExecRequest {
            command: "exit 99".into(),
            env: BTreeMap::new(),
            cwd: None,
            timeout_secs: None,
            session: Some("detached-0".into()),
        }))
        .await;
    assert!(matches!(
        next(&mut duplicate).await,
        GuestEvent::Error { message }
            if message == "command session already exists; a command is never run twice"
    ));

    sleep(Duration::from_secs(2)).await;
    let attack_children = direct_children(agent_pid).await;
    assert_eq!(
        attack_children, EXEC_SESSION_LIMIT,
        "no rejected request spawned a direct child"
    );
    let attack_rss = rss_kib(agent_pid).expect("read attack agent RSS");
    assert!(
        attack_rss.saturating_sub(baseline_rss)
            <= (RETAINED_OUTPUT_LIMIT / 1024 + 64 * 1024) as u64,
        "agent RSS grew from {baseline_rss} KiB to {attack_rss} KiB"
    );
    eprintln!(
        "session limit evidence: attempts={ATTEMPTS} admitted={admitted} rejected={rejected} direct_children={attack_children} rss_before_kib={baseline_rss} rss_after_kib={attack_rss} retained_output_limit={RETAINED_OUTPUT_LIMIT}"
    );

    let mut ping = a.request(&GuestRequest::Ping).await;
    assert!(matches!(next(&mut ping).await, GuestEvent::Ready { .. }));

    let mut signal = a
        .request(&GuestRequest::Signal {
            signal: rustix::process::Signal::CONT.as_raw(),
        })
        .await;
    assert!(matches!(next(&mut signal).await, GuestEvent::Done));

    let mut sync = a.request(&GuestRequest::Sync).await;
    assert!(matches!(next(&mut sync).await, GuestEvent::Done));

    for request in [
        GuestRequest::WorkspaceRead {
            path: "../admission-probe".into(),
        },
        GuestRequest::WorkspaceReadBounded {
            path: "../admission-probe".into(),
            max: 1,
        },
        GuestRequest::WorkspaceWrite {
            path: "../admission-probe".into(),
            mode: 0o600,
            content: "unused".into(),
        },
        GuestRequest::WorkspaceRemove {
            path: "../admission-probe".into(),
        },
        GuestRequest::WriteFile(WriteFile {
            path: "../admission-probe".into(),
            content: "".into(),
            expected_sha256: None,
        }),
    ] {
        let mut connection = a.request(&request).await;
        assert!(
            matches!(next(&mut connection).await, GuestEvent::Error { .. }),
            "invalid filesystem request was dispatched and rejected"
        );
    }

    let mut close = a
        .request(&GuestRequest::Close {
            session: "detached-0".into(),
        })
        .await;
    assert!(matches!(next(&mut close).await, GuestEvent::Done));

    let replacement = timeout(Duration::from_secs(5), async {
        for attempt in 0..100 {
            let mut connection = a
                .request(&GuestRequest::Exec(ExecRequest {
                    command: "exec sleep 100".into(),
                    env: BTreeMap::new(),
                    cwd: None,
                    timeout_secs: None,
                    session: Some(format!("replacement-{attempt}")),
                }))
                .await;
            match next(&mut connection).await {
                GuestEvent::Attached { .. } => return connection,
                GuestEvent::Exec(ExecEvent::Error { message })
                    if message == "guest persistent session limit reached; retry later" =>
                {
                    sleep(Duration::from_millis(10)).await;
                }
                other => panic!("unexpected replacement response: {other:?}"),
            }
        }
        panic!("interactive permit was not released after close and disconnect")
    })
    .await
    .expect("session permit is released after kill, reap, and cleanup");
    assert_eq!(direct_children(agent_pid).await, EXEC_SESSION_LIMIT);

    let mut shutdown = a.request(&GuestRequest::Shutdown).await;
    assert!(matches!(next(&mut shutdown).await, GuestEvent::Done));
    drop(replacement);
    let status = timeout(Duration::from_secs(5), a._child.wait())
        .await
        .expect("shutdown exits the standalone guest agent")
        .expect("wait for guest agent");
    assert!(status.success(), "guest agent exits successfully: {status}");
}

async fn direct_children(parent: u32) -> usize {
    let output = tokio::process::Command::new("ps")
        .args(["-axo", "ppid="])
        .output()
        .await
        .expect("run ps");
    assert!(output.status.success(), "ps status: {}", output.status);
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.trim().parse::<u32>().ok())
        .filter(|&ppid| ppid == parent)
        .count()
}

#[cfg(target_os = "linux")]
fn agent_cgroup(agent: &Agent) -> PathBuf {
    PathBuf::from(format!(
        "/sys/fs/cgroup/anastro-guest-{}",
        agent._child.id().expect("guest agent is running")
    ))
}

#[cfg(target_os = "linux")]
fn cgroup_value(path: &std::path::Path, name: &str) -> usize {
    std::fs::read_to_string(path.join(name))
        .unwrap_or_else(|error| panic!("read {}: {error}", path.join(name).display()))
        .trim()
        .parse()
        .unwrap_or_else(|error| panic!("parse {}: {error}", path.join(name).display()))
}

#[cfg(target_os = "linux")]
fn cgroup_field(path: &std::path::Path, name: &str, field: &str) -> usize {
    std::fs::read_to_string(path.join(name))
        .unwrap_or_else(|error| panic!("read {}: {error}", path.join(name).display()))
        .lines()
        .find_map(|line| line.strip_prefix(&format!("{field} ")))
        .unwrap_or_else(|| panic!("{name} has no {field} field"))
        .parse()
        .unwrap_or_else(|error| panic!("parse {name} {field}: {error}"))
}

#[cfg(target_os = "linux")]
async fn wait_for_path(path: &std::path::Path, exists: bool) {
    timeout(Duration::from_secs(5), async {
        while path.exists() != exists {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{} existence did not become {exists}", path.display()));
}

#[cfg(target_os = "linux")]
async fn session_group(root: &std::path::Path) -> PathBuf {
    timeout(Duration::from_secs(5), async {
        loop {
            let groups = std::fs::read_dir(root)
                .expect("read agent cgroup")
                .filter_map(Result::ok)
                .filter(|entry| entry.file_name().to_string_lossy().starts_with("session-"))
                .map(|entry| entry.path())
                .collect::<Vec<_>>();
            if groups.len() == 1 {
                return groups.into_iter().next().unwrap();
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("one session cgroup appears")
}

#[cfg(target_os = "linux")]
async fn wait_for_pid_file(path: &std::path::Path) -> u32 {
    timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(text) = std::fs::read_to_string(path)
                && let Ok(pid) = text.trim().parse()
            {
                return pid;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{} was not written", path.display()))
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn cgroup_contains_setsid_reparent_fork_pressure_and_browser_like_grandchildren() {
    let mut agent = Agent::start("descendant-cgroup").await;
    let root = agent_cgroup(&agent);
    if !root.is_dir() {
        eprintln!(
            "skipping cgroup runtime assertions: this Linux test runner has no delegated cgroup v2 hierarchy"
        );
        agent.shutdown().await;
        return;
    }

    let aggregate = EXEC_SESSION_LIMIT * SESSION_PROCESS_LIMIT
        + anastro_guest::session::TERMINAL_SESSION_LIMIT * SESSION_PROCESS_LIMIT
        + anastro_guest::containment::BROWSER_PROCESS_LIMIT;
    assert_eq!(cgroup_value(&root, "pids.max"), aggregate);

    // Fill one session exactly to its kernel process limit. The shell is one
    // member and the 63 sleeping children are the rest.
    let fork_trigger = agent._dir.0.join("try-excess-fork");
    let mut full = agent
        .request(&exec_req(
            &format!(
                "test \"$(cat /sys/fs/cgroup/pids.max)\" -eq {}; \
                 awk -F: '$3 != \"/\" {{ exit 1 }}' /proc/self/cgroup; \
                 if printf max > /sys/fs/cgroup/pids.max 2>/dev/null; then exit 1; fi; \
                 for _ in $(seq 1 {}); do sleep 300 & done; echo READY; \
                 while [ ! -e {} ]; do :; done; sleep 300 & wait",
                SESSION_PROCESS_LIMIT,
                SESSION_PROCESS_LIMIT - 1,
                fork_trigger.display(),
            ),
            Some("full-tree"),
        ))
        .await;
    assert!(matches!(next(&mut full).await, GuestEvent::Attached { .. }));
    loop {
        if matches!(
            next(&mut full).await,
            GuestEvent::Exec(ExecEvent::Stdout { data }) if data.contains("READY")
        ) {
            break;
        }
    }
    let full_group = session_group(&root).await;
    timeout(Duration::from_secs(5), async {
        while cgroup_value(&full_group, "pids.current") != SESSION_PROCESS_LIMIT {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the session reaches its exact process quota");
    assert_eq!(cgroup_value(&full_group, "pids.max"), SESSION_PROCESS_LIMIT);
    std::fs::write(&fork_trigger, b"try one more").unwrap();
    timeout(Duration::from_secs(5), async {
        while cgroup_field(&full_group, "pids.events", "max") == 0 {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the kernel rejects the excess fork");
    assert_eq!(
        cgroup_value(&full_group, "pids.current"),
        SESSION_PROCESS_LIMIT
    );

    let mut ping = agent.request(&GuestRequest::Ping).await;
    assert!(matches!(next(&mut ping).await, GuestEvent::Ready { .. }));
    let mut sync = agent.request(&GuestRequest::Sync).await;
    assert!(matches!(next(&mut sync).await, GuestEvent::Done));
    let mut close = agent
        .request(&GuestRequest::Close {
            session: "full-tree".into(),
        })
        .await;
    assert!(matches!(next(&mut close).await, GuestEvent::Done));
    wait_for_path(&full_group, false).await;

    // Each command double-forks through shell grandchildren, calls setsid,
    // leaves a reparented sleeper, then exits its tracked shell. Completion
    // means the permit stayed held until cgroup.kill removed that sleeper.
    for attempt in 0..12 {
        let escaped = agent._dir.0.join(format!("escaped-{attempt}"));
        let browser_like = agent._dir.0.join(format!("browser-like-{attempt}"));
        let command = format!(
            "setsid sh -c 'sh -c \"sleep 300 </dev/null >/dev/null 2>&1 & echo \\$! > {}\" &' & \
             sh -c 'sh -c \"sleep 300 </dev/null >/dev/null 2>&1 & echo \\$! > {}; wait\" & wait' & \
             while [ ! -s {} ] || [ ! -s {} ]; do sleep 0.01; done",
            escaped.display(),
            browser_like.display(),
            escaped.display(),
            browser_like.display(),
        );
        let result = agent
            .exec(&command, |request| {
                request.session = Some(format!("escape-{attempt}"));
            })
            .await;
        assert_eq!(result.code, Some(0), "escape helper {attempt}: {result:?}");
        let escaped_pid = wait_for_pid_file(&escaped).await;
        let browser_pid = wait_for_pid_file(&browser_like).await;
        wait_for_path(Path::new(&format!("/proc/{escaped_pid}")), false).await;
        wait_for_path(Path::new(&format!("/proc/{browser_pid}")), false).await;
        assert_eq!(
            std::fs::read_dir(&root)
                .expect("read root after cleanup")
                .filter_map(Result::ok)
                .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                .count(),
            0,
            "attempt {attempt} left no process cgroup"
        );
    }

    // A shell startup hook is request-controlled. The cgroup launcher keeps
    // its name encoded until after attachment, so the hook's escaped child is
    // still a member and is gone before the session reports its exit.
    let hook = agent._dir.0.join("bash-env-hook");
    let hook_pid = agent._dir.0.join("bash-env-pid");
    std::fs::write(
        &hook,
        format!(
            "sleep 300 </dev/null >/dev/null 2>&1 & echo $! > {}\n",
            hook_pid.display()
        ),
    )
    .unwrap();
    let result = agent
        .exec("exit 0", |request| {
            request.session = Some("startup-hook".into());
            request
                .env
                .insert("BASH_ENV".into(), hook.display().to_string());
        })
        .await;
    assert_eq!(result.code, Some(0), "startup hook command: {result:?}");
    let hook_child = wait_for_pid_file(&hook_pid).await;
    wait_for_path(Path::new(&format!("/proc/{hook_child}")), false).await;

    let terminal_pid = agent._dir.0.join("terminal-escaped");
    let mut terminal = agent
        .request(&GuestRequest::Terminal {
            rows: 24,
            cols: 80,
            env: BTreeMap::new(),
            session: Some("escaped-terminal".into()),
        })
        .await;
    assert!(matches!(
        next(&mut terminal).await,
        GuestEvent::Attached { .. }
    ));
    terminal
        .w
        .write_all(
            format!(
                "setsid sh -c 'sleep 300 </dev/null >/dev/null 2>&1 & echo $! > {}'\r",
                terminal_pid.display()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let terminal_child = wait_for_pid_file(&terminal_pid).await;
    let mut close = agent
        .request(&GuestRequest::Close {
            session: "escaped-terminal".into(),
        })
        .await;
    assert!(matches!(next(&mut close).await, GuestEvent::Done));
    wait_for_path(Path::new(&format!("/proc/{terminal_child}")), false).await;

    let mut final_ping = agent.request(&GuestRequest::Ping).await;
    assert!(matches!(
        next(&mut final_ping).await,
        GuestEvent::Ready { .. }
    ));
    agent.shutdown().await;
}

#[tokio::test]
async fn exec_output_env_and_exit() {
    let a = Agent::start("exec").await;
    let r = a
        .exec("echo out; echo \"$FOO\" >&2; pwd; exit 7", |r| {
            r.env.insert("FOO".into(), "secret value".into());
            r.cwd = Some("/tmp".into());
        })
        .await;
    let cwd = std::fs::canonicalize("/tmp").unwrap();
    assert_eq!(r.stdout, format!("out\n{}\n", cwd.display()));
    assert_eq!(r.stderr, "secret value\n");
    assert_eq!((r.code, r.signal), (Some(7), None));
}

#[tokio::test]
async fn sigint_then_sigkill() {
    let a = Agent::start("signal").await;
    let mut c = a
        .request(&GuestRequest::Exec(ExecRequest {
            command: "trap 'echo got INT' INT; sleep 100 & wait; sleep 100".into(),
            env: BTreeMap::new(),
            cwd: None,
            timeout_secs: None,
            session: None,
        }))
        .await;
    sleep(Duration::from_millis(300)).await;
    c.send(&GuestRequest::Signal { signal: 2 }).await.unwrap();
    sleep(Duration::from_millis(300)).await;
    c.send(&GuestRequest::Signal { signal: 9 }).await.unwrap();
    let r = timeout(Duration::from_secs(5), c.exec_result())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r.stdout, "got INT\n");
    assert_eq!(r.signal, Some(9));
}

#[tokio::test]
async fn timeout_kills() {
    let a = Agent::start("timeout").await;
    let r = a.exec("sleep 100", |r| r.timeout_secs = Some(1)).await;
    assert_eq!(r.signal, Some(9));
    assert!(r.errors[0].contains("timed out"), "{r:?}");
}

#[tokio::test]
async fn terminal_with_resize_and_env() {
    let a = Agent::start("terminal").await;
    let mut t = a
        .request(&GuestRequest::Terminal {
            rows: 30,
            cols: 90,
            env: [("ANASTRO_T".to_owned(), "from-spec".to_owned())].into(),
            session: None,
        })
        .await;
    t.w.write_all(b"stty size; echo \"$ANASTRO_T\"-seen\r")
        .await
        .unwrap();
    let mut out = Vec::new();
    let mut buf = [0u8; 1024];
    while !String::from_utf8_lossy(&out).contains("from-spec-seen") {
        let n = timeout(Duration::from_secs(10), t.r.read(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert!(n > 0, "closed: {}", String::from_utf8_lossy(&out));
        out.extend_from_slice(&buf[..n]);
    }
    t.w.write_all(b"\x1b[8;33;101tstty size; exit\r")
        .await
        .unwrap();
    timeout(Duration::from_secs(10), t.r.read_to_end(&mut out))
        .await
        .unwrap()
        .unwrap();
    let out = String::from_utf8_lossy(&out);
    assert!(out.contains("30 90"), "{out}");
    assert!(out.contains("33 101"), "{out}");
}

#[tokio::test]
async fn blocked_terminal_writer_has_bounded_repeated_close_work() {
    const CLOSES: usize = 5_000;
    const MAX_RSS_GROWTH_KIB: u64 = 16 << 10;

    let mut a = Agent::start("terminal-close-bound").await;
    let mut terminal = a
        .request(&GuestRequest::Terminal {
            rows: 24,
            cols: 80,
            env: BTreeMap::new(),
            session: Some("blocked-writer".into()),
        })
        .await;
    assert!(matches!(
        next(&mut terminal).await,
        GuestEvent::Attached { .. }
    ));
    terminal.w.write_all(b"sleep 600\r").await.unwrap();
    sleep(Duration::from_millis(100)).await;

    let mut terminal_output = terminal.r;
    let mut terminal_input = terminal.w;
    let flood = tokio::spawn(async move { terminal_input.write_all(&vec![b'x'; 16 << 20]).await });
    sleep(Duration::from_millis(200)).await;
    assert!(
        !flood.is_finished(),
        "the sleeping foreground process leaves PTY input blocked"
    );
    let pid = a._child.id().expect("guest agent is running");
    let rss_before = rss_kib(pid).expect("read baseline agent RSS");

    let started = Instant::now();
    let mut first_close = None;
    for _ in 0..CLOSES {
        let mut close = a
            .request(&GuestRequest::Close {
                session: "blocked-writer".into(),
            })
            .await;
        assert!(matches!(next(&mut close).await, GuestEvent::Done));
        first_close.get_or_insert_with(|| started.elapsed());
    }
    let close_elapsed = started.elapsed();
    assert!(
        first_close.unwrap() < Duration::from_secs(2),
        "priority close responds promptly: {:?}",
        first_close.unwrap()
    );
    assert!(
        close_elapsed < Duration::from_secs(20),
        "{CLOSES} idempotent closes finish promptly: {close_elapsed:?}"
    );

    let flood_result = timeout(Duration::from_secs(3), flood)
        .await
        .expect("close interrupts the blocked input path")
        .expect("input task does not panic");
    assert!(flood_result.is_err(), "the closed terminal rejects input");
    let mut rest = Vec::new();
    let ended = timeout(
        Duration::from_secs(3),
        terminal_output.read_to_end(&mut rest),
    )
    .await
    .expect("terminal output closes");
    // Linux resets a TCP connection closed with the flood still unread.
    if let Err(error) = ended {
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::ConnectionReset,
            "terminal output ends: {error}"
        );
    }

    let rss_after = rss_kib(pid).expect("read final agent RSS");
    assert!(
        rss_after <= rss_before + MAX_RSS_GROWTH_KIB,
        "repeated closes retain at most {MAX_RSS_GROWTH_KIB} KiB: before={rss_before}, after={rss_after}"
    );
    eprintln!(
        "terminal close stress: first={:?}, all={close_elapsed:?}, rss_delta={} KiB",
        first_close.unwrap(),
        rss_after.saturating_sub(rss_before)
    );
    let mut ping = a.request(&GuestRequest::Ping).await;
    assert!(matches!(next(&mut ping).await, GuestEvent::Ready { .. }));
    a.shutdown().await;
}

#[tokio::test]
async fn two_terminal_closes_race_to_the_same_done_result() {
    let mut a = Agent::start("terminal-two-closes").await;
    let mut terminal = a
        .request(&GuestRequest::Terminal {
            rows: 24,
            cols: 80,
            env: BTreeMap::new(),
            session: Some("two-closes".into()),
        })
        .await;
    assert!(matches!(
        next(&mut terminal).await,
        GuestEvent::Attached { .. }
    ));
    terminal.w.write_all(b"sleep 600\r").await.unwrap();

    let request = GuestRequest::Close {
        session: "two-closes".into(),
    };
    let (mut first, mut second) = tokio::join!(a.request(&request), a.request(&request));
    let (first, second) = tokio::join!(next(&mut first), next(&mut second));
    assert!(matches!(first, GuestEvent::Done));
    assert!(matches!(second, GuestEvent::Done));
    timeout(
        Duration::from_secs(3),
        terminal.r.read_to_end(&mut Vec::new()),
    )
    .await
    .expect("racing close ends the terminal")
    .expect("terminal output ends cleanly");
    a.shutdown().await;
}

#[tokio::test]
async fn terminal_close_races_process_exit_without_stranding_the_writer() {
    let mut a = Agent::start("terminal-close-exit").await;
    for attempt in 0..8 {
        let session = format!("close-exit-{attempt}");
        let mut terminal = a
            .request(&GuestRequest::Terminal {
                rows: 24,
                cols: 80,
                env: BTreeMap::new(),
                session: Some(session.clone()),
            })
            .await;
        assert!(matches!(
            next(&mut terminal).await,
            GuestEvent::Attached { .. }
        ));
        terminal.w.write_all(b"sleep 0.01; exit\r").await.unwrap();
        if attempt % 2 == 0 {
            tokio::task::yield_now().await;
        } else {
            sleep(Duration::from_millis(15)).await;
        }
        let mut close = a.request(&GuestRequest::Close { session }).await;
        assert!(matches!(next(&mut close).await, GuestEvent::Done));
        timeout(
            Duration::from_secs(3),
            terminal.r.read_to_end(&mut Vec::new()),
        )
        .await
        .expect("process exit and close release the terminal")
        .expect("terminal output ends cleanly");
    }
    let mut ping = a.request(&GuestRequest::Ping).await;
    assert!(matches!(next(&mut ping).await, GuestEvent::Ready { .. }));
    a.shutdown().await;
}

#[tokio::test]
async fn a_terminal_says_what_runs_in_its_foreground() {
    let a = Agent::start("foreground").await;
    let mut t = a
        .request(&GuestRequest::Terminal {
            rows: 24,
            cols: 80,
            env: BTreeMap::new(),
            session: None,
        })
        .await;
    t.w.write_all(b"sleep 2\r").await.unwrap();
    let mut out = Vec::new();
    let mut buf = [0u8; 1024];
    // Nothing's said while the shell is in the foreground, as it starts.
    while !String::from_utf8_lossy(&out).contains("\x1b]6973;\x07") {
        let n = timeout(Duration::from_secs(10), t.r.read(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert!(n > 0, "closed: {}", String::from_utf8_lossy(&out));
        out.extend_from_slice(&buf[..n]);
    }
    let out = String::from_utf8_lossy(&out);
    let running = out
        .find("\x1b]6973;sleep\x07")
        .expect("sleep in the foreground");
    assert!(
        out[running..].contains("\x1b]6973;\x07"),
        "then the shell again: {out:?}"
    );
}

fn exec_req(command: &str, session: Option<&str>) -> GuestRequest {
    GuestRequest::Exec(ExecRequest {
        command: command.into(),
        env: BTreeMap::new(),
        cwd: None,
        timeout_secs: None,
        session: session.map(str::to_owned),
    })
}

/// A connection's next frame, within a few seconds.
async fn next(c: &mut Conn) -> GuestEvent {
    timeout(Duration::from_secs(10), c.recv())
        .await
        .expect("a frame in time")
        .unwrap()
        .expect("not closed")
}

#[tokio::test]
async fn a_command_runs_on_without_its_host_and_resumes_where_it_left_off() {
    let a = Agent::start("resume").await;
    let marker = a._dir.0.join("ran");
    let cmd = format!(
        "echo started >> {}; for i in $(seq 1 30); do echo line$i; echo err$i >&2; sleep 0.02; done; exit 3",
        marker.display()
    );
    let mut c = a.request(&exec_req(&cmd, Some("run-1"))).await;
    assert!(matches!(
        next(&mut c).await,
        GuestEvent::Attached {
            stdout: 0,
            stderr: 0,
            ..
        }
    ));
    let (mut out, mut err) = (String::new(), String::new());
    while !out.contains("line5\n") {
        match next(&mut c).await {
            GuestEvent::Exec(ExecEvent::Stdout { data }) => out += &data,
            GuestEvent::Exec(ExecEvent::Stderr { data }) => err += &data,
            other => panic!("{other:?}"),
        }
    }
    // The host goes, as in a live move; the command doesn't notice.
    drop(c);
    sleep(Duration::from_millis(300)).await;
    let mut c = a
        .request(&GuestRequest::AttachExec {
            session: "run-1".into(),
            stdout: out.len() as u64,
            stderr: err.len() as u64,
        })
        .await;
    match next(&mut c).await {
        GuestEvent::Attached { stdout, stderr, .. } => {
            assert_eq!((stdout, stderr), (out.len() as u64, err.len() as u64))
        }
        other => panic!("{other:?}"),
    }
    let rest = timeout(Duration::from_secs(10), c.exec_result())
        .await
        .unwrap()
        .unwrap();
    out += &rest.stdout;
    err += &rest.stderr;
    let want = |p: &str| (1..=30).map(|i| format!("{p}{i}\n")).collect::<String>();
    assert_eq!(out, want("line"), "nothing lost or sent twice");
    assert_eq!(err, want("err"));
    assert_eq!(rest.code, Some(3));

    // Never again under the same session.
    let mut c = a.request(&exec_req(&cmd, Some("run-1"))).await;
    match next(&mut c).await {
        GuestEvent::Error { message } => assert!(message.contains("never run twice"), "{message}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "started\n");

    // A session nobody has.
    let mut c = a
        .request(&GuestRequest::AttachExec {
            session: "nope".into(),
            stdout: 0,
            stderr: 0,
        })
        .await;
    assert!(matches!(next(&mut c).await, GuestEvent::Error { .. }));
}

#[tokio::test]
async fn without_a_session_the_host_hanging_up_kills_it() {
    let a = Agent::start("legacy").await;
    let marker = a._dir.0.join("survived");
    let cmd = format!("echo up; sleep 1; touch {}", marker.display());
    let mut c = a.request(&exec_req(&cmd, None)).await;
    assert!(matches!(
        next(&mut c).await,
        GuestEvent::Exec(ExecEvent::Stdout { .. })
    ));
    drop(c);
    sleep(Duration::from_millis(1500)).await;
    assert!(!marker.exists(), "killed with the connection");
}

#[tokio::test]
async fn a_named_exec_reaps_its_whole_tree_before_releasing_capacity() {
    let a = Agent::start("exec-group").await;
    let marker = a._dir.0.join("background-survived");
    let command = format!("{{ sleep 1; touch {}; }} & exit 0", marker.display());
    let result = a
        .exec(&command, |request| request.session = Some("group-1".into()))
        .await;
    assert_eq!(result.code, Some(0));
    sleep(Duration::from_millis(1500)).await;
    assert!(!marker.exists(), "the background process tree was killed");
}

#[tokio::test]
async fn a_terminal_resumes_with_its_shell() {
    let a = Agent::start("term-resume").await;
    let open = GuestRequest::Terminal {
        rows: 24,
        cols: 80,
        env: BTreeMap::new(),
        session: Some("term-1".into()),
    };
    let mut t = a.request(&open).await;
    assert!(matches!(
        next(&mut t).await,
        GuestEvent::Attached { stdout: 0, .. }
    ));
    t.w.write_all(b"KEPT=yes; echo set-$((40+2))\r")
        .await
        .unwrap();
    let mut out = Vec::new();
    let mut buf = [0u8; 1024];
    while !String::from_utf8_lossy(&out).contains("set-42") {
        let n = timeout(Duration::from_secs(10), t.r.read(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert!(n > 0, "closed: {}", String::from_utf8_lossy(&out));
        out.extend_from_slice(&buf[..n]);
    }
    drop(t);
    let mut t = a
        .request(&GuestRequest::AttachTerminal {
            session: "term-1".into(),
            offset: out.len() as u64,
        })
        .await;
    match next(&mut t).await {
        GuestEvent::Attached { stdout, .. } => assert_eq!(stdout, out.len() as u64),
        other => panic!("{other:?}"),
    }
    t.w.write_all(b"echo $KEPT-$((1+1))\r").await.unwrap();
    let mut again = Vec::new();
    while !String::from_utf8_lossy(&again).contains("yes-2") {
        let n = timeout(Duration::from_secs(10), t.r.read(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert!(n > 0, "closed: {}", String::from_utf8_lossy(&again));
        again.extend_from_slice(&buf[..n]);
    }
    assert!(
        !String::from_utf8_lossy(&again).contains("set-42"),
        "what it had sent isn't sent again: {}",
        String::from_utf8_lossy(&again)
    );

    // Closed: the shell is hung up and the connection ends.
    let mut c = a
        .request(&GuestRequest::Close {
            session: "term-1".into(),
        })
        .await;
    assert!(matches!(next(&mut c).await, GuestEvent::Done));
    let mut rest = Vec::new();
    timeout(Duration::from_secs(10), t.r.read_to_end(&mut rest))
        .await
        .unwrap()
        .unwrap();
}
