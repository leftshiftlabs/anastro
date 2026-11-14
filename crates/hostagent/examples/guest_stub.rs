//! A stand-in guest agent for the host agent's KVM test (`tests/kvm.rs`). It
//! serves one connection on stdin and stdout, as `socat
//! VSOCK-LISTEN:1024,fork EXEC:guest_stub` hands each one over: just enough
//! of the guest protocol to prove the host's side, not the guest agent
//! (`crates/guest`).

use std::io::{Read, Write};
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use anastro_agent_proto::ExecEvent;
use anastro_agent_proto::guest::{
    GuestEvent, GuestRequest, GuestRequestHeader, REQUEST_HEADER_LEN,
};

type Out = Arc<Mutex<std::io::Stdout>>;

fn read_request(r: &mut impl Read) -> Option<GuestRequest> {
    let mut wire = [0u8; REQUEST_HEADER_LEN];
    r.read_exact(&mut wire).ok()?;
    let header = GuestRequestHeader::decode(wire).ok()?;
    let mut buf = vec![0u8; header.body_len()];
    r.read_exact(&mut buf).ok()?;
    let request: GuestRequest = serde_json::from_slice(&buf).ok()?;
    header.matches(&request).then_some(request)
}

fn write(out: &Out, event: &GuestEvent) {
    let json = serde_json::to_vec(event).unwrap();
    let mut out = out.lock().unwrap();
    out.write_all(&(json.len() as u32).to_be_bytes()).unwrap();
    out.write_all(&json).unwrap();
    out.flush().unwrap();
}

fn main() {
    let out: Out = Arc::new(Mutex::new(std::io::stdout()));
    let mut stdin = std::io::stdin();
    let Some(req) = read_request(&mut stdin) else {
        return;
    };
    match req {
        GuestRequest::Ping => write(
            &out,
            &GuestEvent::Ready {
                version: "stub".into(),
                sessions: false,
            },
        ),
        GuestRequest::Exec(req) => {
            let mut cmd = Command::new("sh");
            cmd.arg("-lc")
                .arg(&req.command)
                .envs(&req.env)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            if let Some(cwd) = &req.cwd {
                cmd.current_dir(cwd);
            }
            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => {
                    write(
                        &out,
                        &GuestEvent::Error {
                            message: e.to_string(),
                        },
                    );
                    return;
                }
            };
            let pid = child.id().to_string();
            std::thread::spawn(move || {
                while let Some(GuestRequest::Signal { signal }) = read_request(&mut stdin) {
                    let _ = Command::new("kill")
                        .arg(format!("-{signal}"))
                        .arg(&pid)
                        .status();
                }
            });
            let pipe = |mut r: Box<dyn Read + Send>, stderr: bool| {
                let out = out.clone();
                std::thread::spawn(move || {
                    let mut buf = [0u8; 4096];
                    while let Ok(n) = r.read(&mut buf) {
                        if n == 0 {
                            break;
                        }
                        let data = String::from_utf8_lossy(&buf[..n]).into_owned();
                        let event = if stderr {
                            ExecEvent::Stderr { data }
                        } else {
                            ExecEvent::Stdout { data }
                        };
                        write(&out, &GuestEvent::Exec(event));
                    }
                })
            };
            let a = pipe(Box::new(child.stdout.take().unwrap()), false);
            let b = pipe(Box::new(child.stderr.take().unwrap()), true);
            let status = child.wait().unwrap();
            let _ = (a.join(), b.join());
            write(
                &out,
                &GuestEvent::Exec(ExecEvent::Exit {
                    code: status.code(),
                    signal: status.signal(),
                }),
            );
            write(&out, &GuestEvent::Done);
        }
        GuestRequest::Terminal { .. } => {
            // A shell on pipes, not a PTY: the bytes are what's under test.
            let mut child = Command::new("sh")
                .arg("-i")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let mut to = child.stdin.take().unwrap();
            std::thread::spawn(move || {
                let _ = std::io::copy(&mut stdin, &mut to);
            });
            for r in [
                Box::new(child.stdout.take().unwrap()) as Box<dyn Read + Send>,
                Box::new(child.stderr.take().unwrap()),
            ] {
                let mut r = r;
                std::thread::spawn(move || {
                    let mut buf = [0u8; 4096];
                    while let Ok(n) = r.read(&mut buf) {
                        let mut out = std::io::stdout();
                        if n == 0 || out.write_all(&buf[..n]).and_then(|()| out.flush()).is_err() {
                            break;
                        }
                    }
                });
            }
            let _ = child.wait();
        }
        GuestRequest::Shutdown => {
            // Before answering: socat ends this process, and what it started,
            // once the host hangs up.
            let _ = Command::new("poweroff").arg("-f").status();
            write(&out, &GuestEvent::Done);
        }
        GuestRequest::Sync => {
            let _ = Command::new("sync").status();
            write(&out, &GuestEvent::Done);
        }
        GuestRequest::Signal { .. } => write(&out, &GuestEvent::Done),
        // Like a guest agent from before sessions (§9.6).
        GuestRequest::AttachExec { .. }
        | GuestRequest::AttachTerminal { .. }
        | GuestRequest::Close { .. }
        | GuestRequest::WorkspaceRead { .. }
        | GuestRequest::WorkspaceReadBounded { .. }
        | GuestRequest::WorkspaceWrite { .. }
        | GuestRequest::WorkspaceRemove { .. }
        | GuestRequest::WriteFile(_)
        | GuestRequest::Browser => write(
            &out,
            &GuestEvent::Error {
                message: "bad request".into(),
            },
        ),
    }
}
