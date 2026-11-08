//! The agent outside a VM (`anastro-guest --listen <socket>`): exec, signals,
//! timeouts and terminals, on Linux. `just kvm-test` checks the same and the
//! rest (vsock, the image's init, the workspace, sync, shutdown) in a guest.
#![cfg(target_os = "linux")]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use anastro_agent_proto::ExecRequest;
use anastro_agent_proto::guest::{GuestEvent, GuestRequest, write_frame};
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
        write_frame(&mut s, req).await.unwrap();
        let (r, w) = tokio::io::split(s);
        Conn { r, w }
    }

    async fn exec(&self, command: &str, f: impl FnOnce(&mut ExecRequest)) -> ExecResult {
        let mut req = ExecRequest {
            command: command.into(),
            env: BTreeMap::new(),
            cwd: None,
            timeout_secs: None,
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
async fn exec_output_env_and_exit() {
    let a = Agent::start("exec").await;
    let r = a
        .exec("echo out; echo \"$FOO\" >&2; pwd; exit 7", |r| {
            r.env.insert("FOO".into(), "secret value".into());
            r.cwd = Some("/tmp".into());
        })
        .await;
    assert_eq!(r.stdout, "out\n/tmp\n");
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
