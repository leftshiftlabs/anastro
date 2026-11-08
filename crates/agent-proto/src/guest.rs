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
    /// Answered by [`GuestEvent::Exec`] frames until its exit, the last one
    /// [`crate::ExecEvent::Exit`] (or `Error`, if it couldn't start). The
    /// host agent may send [`GuestRequest::Signal`] frames on the same
    /// connection, which go to the command's process group; closing the
    /// connection kills the group.
    Exec(ExecRequest),
    /// On an exec's connection, to its process group. As a request of its
    /// own, to every running exec's, answered by [`GuestEvent::Done`].
    Signal { signal: i32 },
    /// A login shell on a PTY: then raw bytes both ways. The host agent sends
    /// window sizes as `\x1b[8;<rows>;<cols>t` in its byte stream. `env` is
    /// added to the shell's environment, as an exec's is (`MachineSpec.env`).
    Terminal {
        rows: u16,
        cols: u16,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
    },
    /// Flush every filesystem (`syncfs`), for checkpoints (§13.7). Answered by
    /// [`GuestEvent::Done`] once they're flushed.
    Sync,
    /// Power off cleanly: answered by [`GuestEvent::Done`], then the VM exits.
    Shutdown,
}

/// Adjacently tagged (`{"type": "exec", "body": {...}}`): an [`ExecEvent`]
/// has a `type` of its own.
///
/// [`ExecEvent`]: crate::ExecEvent
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "body", rename_all = "snake_case")]
pub enum GuestEvent {
    Ready { version: String },
    Exec(crate::ExecEvent),
    Done,
    Error { message: String },
}

/// Frames larger than this are refused: a corrupt length shouldn't make
/// either side allocate gigabytes.
pub const MAX_FRAME: usize = 16 << 20;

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
            },
            GuestEvent::Exec(ExecEvent::Stdout { data: "x".into() }),
            GuestEvent::Exec(ExecEvent::Exit {
                code: None,
                signal: Some(9),
            }),
            GuestEvent::Done,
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
        }))
        .unwrap();
        assert!(matches!(
            serde_json::from_str(&json).unwrap(),
            GuestRequest::Exec(_)
        ));
    }
}
