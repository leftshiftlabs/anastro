//! The host agent and the guest agent (`anastro-guest`, PID 1's first child in
//! every microVM). The guest agent listens on vsock port [`VSOCK_PORT`]; each
//! connection carries one request, as a length-prefixed JSON frame (u32 big
//! endian, then the JSON), and then frames of the response.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ExecRequest;

pub const VSOCK_PORT: u32 = 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GuestRequest {
    /// Answered by one [`GuestEvent::Ready`].
    Ping,
    /// Legacy unbounded workspace reads. New guests refuse these so an old
    /// host cannot silently regain the old truncating behavior.
    WorkspaceRead {
        path: String,
    },
    /// Host-only workspace metadata, with a caller-selected byte limit.
    /// The answer is zero or more [`GuestEvent::WorkspaceDataChunk`] frames
    /// followed by [`GuestEvent::WorkspaceDataEnd`].
    WorkspaceReadBounded {
        path: String,
        max: u64,
    },
    WorkspaceWrite {
        path: String,
        mode: u32,
        content: String,
    },
    WorkspaceRemove {
        path: String,
    },
    /// Answered by [`GuestEvent::Exec`] frames until its exit, the last one
    /// [`crate::ExecEvent::Exit`] (or `Error`, if it couldn't start). The
    /// host agent may send [`GuestRequest::Signal`] frames on the same
    /// connection, which go to the command's process group.
    ///
    /// With a `session`, the first frame is [`GuestEvent::Attached`], and
    /// the command is the guest's to keep (§9.6): a connection that ends
    /// leaves it running, its output kept for [`GuestRequest::AttachExec`].
    /// A session the guest already has is refused, so it never runs twice.
    /// Without one, closing the connection kills the group.
    Exec(ExecRequest),
    /// An exec's session again, from these offsets (bytes of each stream it
    /// printed): [`GuestEvent::Attached`] with where its output starts (later
    /// than asked if what was asked for was dropped), then as for `Exec`. A
    /// session takes one connection at a time: attaching drops the last one.
    /// [`GuestEvent::Error`] if there's no such session.
    AttachExec {
        session: String,
        #[serde(default)]
        stdout: u64,
        #[serde(default)]
        stderr: u64,
    },
    /// On an exec's connection, to its process group. As a request of its
    /// own, to every running exec's, answered by [`GuestEvent::Done`].
    Signal {
        signal: i32,
    },
    /// A login shell on a PTY: then raw bytes both ways. The host agent sends
    /// window sizes as `\x1b[8;<rows>;<cols>t` in its byte stream. `env` is
    /// added to the shell's environment, as an exec's is (`MachineSpec.env`).
    /// With a `session` (from a guest whose [`GuestEvent::Ready`] says
    /// `sessions`), [`GuestEvent::Attached`] comes first and the shell is
    /// kept as an exec is: it ends with the shell, or with
    /// [`GuestRequest::Close`]. Without one, the host hanging up ends it.
    Terminal {
        rows: u16,
        cols: u16,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
    },
    /// A terminal's session again, from `offset` in what it printed:
    /// [`GuestEvent::Attached`], then raw bytes both ways.
    AttachTerminal {
        session: String,
        #[serde(default)]
        offset: u64,
    },
    /// End a session: an exec's process group is killed, a terminal hung up.
    /// Answered by [`GuestEvent::Done`].
    Close {
        session: String,
    },
    /// Flush every filesystem (`syncfs`), for checkpoints (§13.7). Answered by
    /// [`GuestEvent::Done`] once they're flushed.
    Sync,
    /// Replace a file in the workspace, as a person's editor saves it:
    /// answered by [`GuestEvent::Written`], or [`GuestEvent::Conflict`] if it
    /// doesn't hold what `expected_sha256` says.
    WriteFile(crate::WriteFile),
    /// Power off cleanly: answered by [`GuestEvent::Done`], then the VM exits.
    Shutdown,
    /// The machine's browser (§15.3): the guest starts its headless Chromium
    /// if it isn't running and answers [`GuestEvent::Browser`]; then the
    /// connection is raw bytes to the browser's DevTools port. Every
    /// connection reaches the same browser, so what the agent does in it is
    /// what a person watching it sees.
    Browser,
}

/// Adjacently tagged (`{"type": "exec", "body": {...}}`): an [`ExecEvent`]
/// has a `type` of its own.
///
/// [`ExecEvent`]: crate::ExecEvent
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "body", rename_all = "snake_case")]
pub enum GuestEvent {
    /// `sessions`: it keeps commands and terminals across connections
    /// (§9.6), as [`GuestRequest::Exec`] says.
    Ready {
        version: String,
        #[serde(default)]
        sessions: bool,
    },
    /// The session a connection is attached to, and the offsets in each of
    /// its streams (a terminal has only `stdout`) its output starts from.
    Attached {
        session: String,
        stdout: u64,
        #[serde(default)]
        stderr: u64,
    },
    Exec(crate::ExecEvent),
    Done,
    WorkspaceData {
        data: Vec<u8>,
    },
    WorkspaceDataChunk {
        /// Standard padded base64, keeping binary data compact in JSON.
        data: String,
    },
    WorkspaceDataEnd,
    Written(crate::FileWritten),
    /// The file changed since the writer read it: the SHA-256 of what it
    /// holds now, null if it's gone.
    Conflict {
        sha256: Option<String>,
    },
    Error {
        message: String,
    },
    /// The browser's DevTools WebSocket path (`/devtools/browser/<id>`).
    Browser {
        path: String,
    },
}

/// Frames larger than this are refused: a corrupt length shouldn't make
/// either side allocate gigabytes.
pub const MAX_FRAME: usize = 16 << 20;
/// Largest supported bounded workspace read.
pub const WORKSPACE_READ_MAX: usize = 64 << 20;
/// Decoded bytes in each bounded workspace data frame.
pub const WORKSPACE_READ_CHUNK: usize = 256 << 10;

/// Cloud Hypervisor's host side of a guest's vsock is a Unix socket (hybrid
/// vsock): a connection asks for a guest port with this line, and is answered
/// `OK <host port>\n` before the stream is the guest's.
pub fn hybrid_connect_line(port: u32) -> String {
    format!("CONNECT {port}\n")
}

#[cfg(feature = "tokio")]
pub use io::{read_frame, write_frame};

#[cfg(feature = "tokio")]
mod io {
    use std::io;

    use serde::{Serialize, de::DeserializeOwned};
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

    use super::MAX_FRAME;

    /// Reads one frame; `None` at a clean end of stream between frames.
    pub async fn read_frame<T: DeserializeOwned>(
        r: &mut (impl AsyncRead + Unpin),
    ) -> io::Result<Option<T>> {
        let mut len = [0u8; 4];
        match r.read_exact(&mut len).await {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(e),
        }
        let len = u32::from_be_bytes(len) as usize;
        if len > MAX_FRAME {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("frame of {len} bytes"),
            ));
        }
        let mut buf = vec![0; len];
        r.read_exact(&mut buf).await?;
        serde_json::from_slice(&buf)
            .map(Some)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    pub async fn write_frame<T: Serialize>(
        w: &mut (impl AsyncWrite + Unpin),
        msg: &T,
    ) -> io::Result<()> {
        let json = serde_json::to_vec(msg)?;
        let len = u32::try_from(json.len())
            .ok()
            .filter(|&l| l as usize <= MAX_FRAME)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "frame too large"))?;
        let mut buf = Vec::with_capacity(4 + json.len());
        buf.extend_from_slice(&len.to_be_bytes());
        buf.extend_from_slice(&json);
        w.write_all(&buf).await?;
        w.flush().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ExecEvent;

    #[test]
    fn events_round_trip() {
        for ev in [
            GuestEvent::Ready {
                version: "1".into(),
                sessions: true,
            },
            GuestEvent::Attached {
                session: "s".into(),
                stdout: 3,
                stderr: 0,
            },
            GuestEvent::Exec(ExecEvent::Stdout { data: "x".into() }),
            GuestEvent::Exec(ExecEvent::Moved {
                stdout: 1,
                stderr: 2,
            }),
            GuestEvent::Exec(ExecEvent::Exit {
                code: None,
                signal: Some(9),
            }),
            GuestEvent::Done,
            GuestEvent::WorkspaceDataChunk {
                data: "Y2h1bms=".into(),
            },
            GuestEvent::WorkspaceDataEnd,
            GuestEvent::Browser {
                path: "/devtools/browser/x".into(),
            },
            GuestEvent::Error {
                message: "m".into(),
            },
        ] {
            let json = serde_json::to_string(&ev).unwrap();
            let back: GuestEvent = serde_json::from_str(&json).unwrap();
            assert_eq!(serde_json::to_string(&back).unwrap(), json);
        }
        let json = serde_json::to_string(&GuestRequest::Exec(crate::ExecRequest {
            command: "true".into(),
            env: Default::default(),
            cwd: None,
            timeout_secs: None,
            session: None,
        }))
        .unwrap();
        assert!(!json.contains("session"), "{json}");
        // An older guest agent's ping.
        let old: GuestEvent =
            serde_json::from_str(r#"{"type":"ready","body":{"version":"0"}}"#).unwrap();
        assert!(matches!(
            old,
            GuestEvent::Ready {
                sessions: false,
                ..
            }
        ));
        assert!(matches!(
            serde_json::from_str(&json).unwrap(),
            GuestRequest::Exec(_)
        ));
        let bounded = serde_json::to_string(&GuestRequest::WorkspaceReadBounded {
            path: "lock".into(),
            max: 64 << 20,
        })
        .unwrap();
        assert!(bounded.contains("workspace_read_bounded"));
        assert!(!bounded.contains(r#"\"type\":\"workspace_read\""#));
    }
}
