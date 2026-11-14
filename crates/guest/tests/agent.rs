//! The agent outside a VM (`anastro-guest --listen <socket>`): exec, signals,
//! timeouts and terminals, on Linux and macOS. `just kvm-test` checks the same and the
//! rest (vsock, the image's init, the workspace, sync, shutdown) in a guest.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use anastro_agent_proto::guest::{GuestEvent, GuestRequest, write_request};
use anastro_agent_proto::{ExecEvent, ExecRequest, WriteFile};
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
        let child = tokio::process::Command::new(env!("CARGO_BIN_EXE_anastro-guest"))
            .arg("--listen")
            .arg(&socket)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        while !socket.exists() {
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
}

#[tokio::test]
async fn ping() {
    let a = Agent::start("ping").await;
    let ev = a.request(&GuestRequest::Ping).await.recv().await.unwrap();
    assert!(matches!(ev, Some(GuestEvent::Ready { .. })), "{ev:?}");
}

#[tokio::test]
async fn interactive_saturation_preserves_every_critical_listener_operation() {
    const INTERACTIVE_LIMIT: usize = 48;

    let mut a = Agent::start("reserved-operations").await;
    let mut interactive = Vec::new();
    for index in 0..INTERACTIVE_LIMIT {
        let mut connection = a
            .request(&GuestRequest::Exec(ExecRequest {
                command: "parent=$PPID; while kill -0 \"$parent\" 2>/dev/null; do sleep 1; done"
                    .into(),
                env: BTreeMap::new(),
                cwd: None,
                timeout_secs: None,
                session: Some(format!("held-{index}")),
            }))
            .await;
        assert!(matches!(
            next(&mut connection).await,
            GuestEvent::Attached { .. }
        ));
        interactive.push(connection);
    }

    let mut rejected = a
        .request(&GuestRequest::Exec(ExecRequest {
            command: "exit 99".into(),
            env: BTreeMap::new(),
            cwd: None,
            timeout_secs: None,
            session: Some("over-limit".into()),
        }))
        .await;
    assert!(matches!(
        next(&mut rejected).await,
        GuestEvent::Error { message }
            if message == "guest interactive operation limit reached; retry later"
    ));

    let mut ping = a.request(&GuestRequest::Ping).await;
    assert!(matches!(next(&mut ping).await, GuestEvent::Ready { .. }));

    let mut signal = a.request(&GuestRequest::Signal { signal: 18 }).await;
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
            session: "held-0".into(),
        })
        .await;
    assert!(matches!(next(&mut close).await, GuestEvent::Done));
    drop(interactive.remove(0));

    let replacement = timeout(Duration::from_secs(5), async {
        for attempt in 0..100 {
            let mut connection = a
                .request(&GuestRequest::Exec(ExecRequest {
                    command:
                        "parent=$PPID; while kill -0 \"$parent\" 2>/dev/null; do sleep 1; done"
                            .into(),
                    env: BTreeMap::new(),
                    cwd: None,
                    timeout_secs: None,
                    session: Some(format!("replacement-{attempt}")),
                }))
                .await;
            match next(&mut connection).await {
                GuestEvent::Attached { .. } => return connection,
                GuestEvent::Error { message }
                    if message == "guest interactive operation limit reached; retry later" =>
                {
                    sleep(Duration::from_millis(10)).await;
                }
                other => panic!("unexpected replacement response: {other:?}"),
            }
        }
        panic!("interactive permit was not released after close and disconnect")
    })
    .await
    .expect("interactive permit is released");
    assert_eq!(interactive.len() + 1, INTERACTIVE_LIMIT);

    let mut shutdown = a.request(&GuestRequest::Shutdown).await;
    assert!(matches!(next(&mut shutdown).await, GuestEvent::Done));
    drop(replacement);
    drop(interactive);
    let status = timeout(Duration::from_secs(5), a._child.wait())
        .await
        .expect("shutdown exits the standalone guest agent")
        .expect("wait for guest agent");
    assert!(status.success(), "guest agent exits successfully: {status}");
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
