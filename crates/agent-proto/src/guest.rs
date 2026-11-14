//! The host agent and the guest agent (`anastro-guest`, PID 1's first child in
//! every microVM). The guest agent listens on vsock port [`VSOCK_PORT`]; each
//! connection carries one versioned, classified request header and its JSON
//! body, then length-prefixed JSON frames of the response.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ExecRequest;

pub const VSOCK_PORT: u32 = 1024;

/// Versioned host-to-guest request framing. Responses keep the ordinary
/// length-prefixed JSON framing used by [`read_frame`] and [`write_frame`].
pub const REQUEST_PROTOCOL_VERSION: u8 = 1;
pub const REQUEST_HEADER_LEN: usize = 12;
const REQUEST_MAGIC: [u8; 4] = *b"ANRQ";

/// Bound for management and Close request bodies, and for signal frames sent
/// after an exec request. Data-bearing requests retain [`MAX_FRAME`].
pub const MAX_CONTROL_REQUEST: usize = 64 << 10;
/// Session identifiers are opaque routing keys, not response payloads. Keep
/// them small enough to store and echo in successful attachment frames.
pub const SESSION_ID_MAX: usize = 256;
/// Chromium's DevTools path is a small opaque routing value.
pub const BROWSER_PATH_MAX: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum GuestRequestClass {
    Other = 0,
    Filesystem = 1,
}

impl GuestRequestClass {
    fn from_wire(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Other),
            1 => Some(Self::Filesystem),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum GuestRequestKind {
    Ping = 1,
    WorkspaceRead = 2,
    WorkspaceReadBounded = 3,
    WorkspaceWrite = 4,
    WorkspaceRemove = 5,
    Exec = 6,
    AttachExec = 7,
    Signal = 8,
    Terminal = 9,
    AttachTerminal = 10,
    Close = 11,
    Sync = 12,
    WriteFile = 13,
    Shutdown = 14,
    Browser = 15,
}

impl GuestRequestKind {
    fn from_wire(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Ping),
            2 => Some(Self::WorkspaceRead),
            3 => Some(Self::WorkspaceReadBounded),
            4 => Some(Self::WorkspaceWrite),
            5 => Some(Self::WorkspaceRemove),
            6 => Some(Self::Exec),
            7 => Some(Self::AttachExec),
            8 => Some(Self::Signal),
            9 => Some(Self::Terminal),
            10 => Some(Self::AttachTerminal),
            11 => Some(Self::Close),
            12 => Some(Self::Sync),
            13 => Some(Self::WriteFile),
            14 => Some(Self::Shutdown),
            15 => Some(Self::Browser),
            _ => None,
        }
    }

    pub fn class(self) -> GuestRequestClass {
        match self {
            Self::WorkspaceRead
            | Self::WorkspaceReadBounded
            | Self::WorkspaceWrite
            | Self::WorkspaceRemove
            | Self::Sync
            | Self::WriteFile => GuestRequestClass::Filesystem,
            Self::Ping
            | Self::Exec
            | Self::AttachExec
            | Self::Signal
            | Self::Terminal
            | Self::AttachTerminal
            | Self::Close
            | Self::Shutdown
            | Self::Browser => GuestRequestClass::Other,
        }
    }

    pub fn max_body_len(self) -> usize {
        match self {
            Self::Ping | Self::Signal | Self::Close | Self::Sync | Self::Shutdown => {
                MAX_CONTROL_REQUEST
            }
            Self::WorkspaceRead
            | Self::WorkspaceReadBounded
            | Self::WorkspaceWrite
            | Self::WorkspaceRemove
            | Self::Exec
            | Self::AttachExec
            | Self::Terminal
            | Self::AttachTerminal
            | Self::WriteFile
            | Self::Browser => MAX_FRAME,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GuestRequestHeader {
    kind: GuestRequestKind,
    body_len: usize,
}

impl GuestRequestHeader {
    pub fn new(kind: GuestRequestKind, body_len: usize) -> std::io::Result<Self> {
        if body_len > kind.max_body_len() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("{kind:?} request body of {body_len} bytes"),
            ));
        }
        Ok(Self { kind, body_len })
    }

    pub fn kind(self) -> GuestRequestKind {
        self.kind
    }

    pub fn class(self) -> GuestRequestClass {
        self.kind.class()
    }

    pub fn body_len(self) -> usize {
        self.body_len
    }

    pub fn encode(self) -> [u8; REQUEST_HEADER_LEN] {
        let mut wire = [0u8; REQUEST_HEADER_LEN];
        wire[..4].copy_from_slice(&REQUEST_MAGIC);
        wire[4] = REQUEST_PROTOCOL_VERSION;
        wire[5] = self.class() as u8;
        wire[6] = self.kind as u8;
        wire[7] = 0;
        wire[8..].copy_from_slice(&(self.body_len as u32).to_be_bytes());
        wire
    }

    pub fn decode(wire: [u8; REQUEST_HEADER_LEN]) -> std::io::Result<Self> {
        let invalid =
            |message: String| std::io::Error::new(std::io::ErrorKind::InvalidData, message);
        if wire[..4] != REQUEST_MAGIC {
            return Err(invalid("bad guest request magic".into()));
        }
        if wire[4] != REQUEST_PROTOCOL_VERSION {
            return Err(invalid(format!(
                "unsupported guest request protocol {}",
                wire[4]
            )));
        }
        let class = GuestRequestClass::from_wire(wire[5])
            .ok_or_else(|| invalid(format!("unknown guest request class {}", wire[5])))?;
        let kind = GuestRequestKind::from_wire(wire[6])
            .ok_or_else(|| invalid(format!("unknown guest request kind {}", wire[6])))?;
        if class != kind.class() {
            return Err(invalid(format!(
                "guest request class {class:?} does not match {kind:?}"
            )));
        }
        if wire[7] != 0 {
            return Err(invalid("unsupported guest request flags".into()));
        }
        let body_len = u32::from_be_bytes(wire[8..].try_into().expect("four-byte length")) as usize;
        Self::new(kind, body_len)
    }

    pub fn matches(self, request: &GuestRequest) -> bool {
        self.kind == request.kind()
    }
}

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

impl GuestRequest {
    pub fn kind(&self) -> GuestRequestKind {
        match self {
            Self::Ping => GuestRequestKind::Ping,
            Self::WorkspaceRead { .. } => GuestRequestKind::WorkspaceRead,
            Self::WorkspaceReadBounded { .. } => GuestRequestKind::WorkspaceReadBounded,
            Self::WorkspaceWrite { .. } => GuestRequestKind::WorkspaceWrite,
            Self::WorkspaceRemove { .. } => GuestRequestKind::WorkspaceRemove,
            Self::Exec(_) => GuestRequestKind::Exec,
            Self::AttachExec { .. } => GuestRequestKind::AttachExec,
            Self::Signal { .. } => GuestRequestKind::Signal,
            Self::Terminal { .. } => GuestRequestKind::Terminal,
            Self::AttachTerminal { .. } => GuestRequestKind::AttachTerminal,
            Self::Close { .. } => GuestRequestKind::Close,
            Self::Sync => GuestRequestKind::Sync,
            Self::WriteFile(_) => GuestRequestKind::WriteFile,
            Self::Shutdown => GuestRequestKind::Shutdown,
            Self::Browser => GuestRequestKind::Browser,
        }
    }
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
pub use io::{
    frame_len, read_frame, read_request, read_request_body, read_request_header, write_frame,
    write_frame_sized, write_request,
};

#[cfg(feature = "tokio")]
mod io {
    use std::io;

    use serde::{Serialize, de::DeserializeOwned};
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

    use super::{GuestRequest, GuestRequestHeader, MAX_FRAME, REQUEST_HEADER_LEN};

    /// Reads and validates the bounded request header without allocating its
    /// declared body. `None` is only a clean EOF before any header byte.
    pub async fn read_request_header(
        r: &mut (impl AsyncRead + Unpin),
    ) -> io::Result<Option<GuestRequestHeader>> {
        let mut wire = [0u8; REQUEST_HEADER_LEN];
        match r.read_exact(&mut wire[..1]).await {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(e),
        }
        r.read_exact(&mut wire[1..]).await?;
        GuestRequestHeader::decode(wire).map(Some)
    }

    /// Reads a request body after its caller has admitted the header's class,
    /// request count, and byte charge.
    pub async fn read_request_body(
        r: &mut (impl AsyncRead + Unpin),
        header: GuestRequestHeader,
    ) -> io::Result<GuestRequest> {
        let mut body = vec![0; header.body_len()];
        r.read_exact(&mut body).await?;
        let request: GuestRequest = serde_json::from_slice(&body)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        if !header.matches(&request) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "guest request header {:?} does not match {:?}",
                    header.kind(),
                    request.kind()
                ),
            ));
        }
        Ok(request)
    }

    pub async fn read_request(
        r: &mut (impl AsyncRead + Unpin),
    ) -> io::Result<Option<GuestRequest>> {
        let Some(header) = read_request_header(r).await? else {
            return Ok(None);
        };
        read_request_body(r, header).await.map(Some)
    }

    pub async fn write_request(
        w: &mut (impl AsyncWrite + Unpin),
        request: &GuestRequest,
    ) -> io::Result<()> {
        let body = serde_json::to_vec(request)?;
        let header = GuestRequestHeader::new(request.kind(), body.len())?;
        w.write_all(&header.encode()).await?;
        w.write_all(&body).await?;
        w.flush().await
    }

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

    struct ByteCounter(usize);

    impl io::Write for ByteCounter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0 = self
                .0
                .checked_add(bytes.len())
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "frame too large"))?;
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Measure a JSON frame without allocating its serialized body. Callers
    /// that enforce memory quotas use this before reserving response bytes.
    pub fn frame_len<T: Serialize>(msg: &T) -> io::Result<usize> {
        let mut counter = ByteCounter(0);
        serde_json::to_writer(&mut counter, msg)?;
        Ok(counter.0)
    }

    /// Write a frame whose measured JSON length has already been admitted.
    /// The length prefix and JSON body are written separately, so the wire
    /// frame is not copied into a second allocation.
    pub async fn write_frame_sized<T: Serialize>(
        w: &mut (impl AsyncWrite + Unpin),
        msg: &T,
        measured_len: usize,
        max_len: usize,
    ) -> io::Result<()> {
        let len = u32::try_from(measured_len)
            .ok()
            .filter(|&len| len as usize <= max_len && len as usize <= MAX_FRAME)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "frame too large"))?;
        let json = serde_json::to_vec(msg)?;
        if json.len() != measured_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "frame changed while serializing",
            ));
        }
        w.write_all(&len.to_be_bytes()).await?;
        w.write_all(&json).await?;
        w.flush().await
    }

    pub async fn write_frame<T: Serialize>(
        w: &mut (impl AsyncWrite + Unpin),
        msg: &T,
    ) -> io::Result<()> {
        let len = frame_len(msg)?;
        write_frame_sized(w, msg, len, MAX_FRAME).await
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

    #[test]
    fn request_header_checks_every_boundary_and_discriminator() {
        for len in [0, 1, MAX_CONTROL_REQUEST] {
            let header = GuestRequestHeader::new(GuestRequestKind::Ping, len).unwrap();
            assert_eq!(GuestRequestHeader::decode(header.encode()).unwrap(), header);
        }
        assert!(GuestRequestHeader::new(GuestRequestKind::Ping, MAX_CONTROL_REQUEST + 1).is_err());
        let data = GuestRequestHeader::new(GuestRequestKind::Exec, MAX_FRAME).unwrap();
        assert_eq!(GuestRequestHeader::decode(data.encode()).unwrap(), data);
        assert!(GuestRequestHeader::new(GuestRequestKind::Exec, MAX_FRAME + 1).is_err());

        let valid = GuestRequestHeader::new(GuestRequestKind::WorkspaceWrite, 1)
            .unwrap()
            .encode();
        for (index, value) in [(0, b'X'), (4, 2), (5, 0), (6, 0xff), (7, 1)] {
            let mut malformed = valid;
            malformed[index] = value;
            assert!(
                GuestRequestHeader::decode(malformed).is_err(),
                "header byte {index} must be validated"
            );
        }
    }

    #[cfg(feature = "tokio")]
    #[tokio::test]
    async fn request_framing_rejects_truncation_and_kind_mismatch() {
        let request = GuestRequest::WorkspaceRemove { path: "x".into() };
        let mut wire = Vec::new();
        write_request(&mut wire, &request).await.unwrap();
        assert!(matches!(
            read_request(&mut wire.as_slice()).await.unwrap(),
            Some(GuestRequest::WorkspaceRemove { path }) if path == "x"
        ));

        for cut in [
            0,
            1,
            REQUEST_HEADER_LEN - 1,
            REQUEST_HEADER_LEN,
            wire.len() - 1,
        ] {
            let result = read_request(&mut &wire[..cut]).await;
            if cut == 0 {
                assert!(result.unwrap().is_none());
            } else {
                assert!(result.is_err(), "cut at {cut} must be a truncated frame");
            }
        }

        let body = serde_json::to_vec(&GuestRequest::Sync).unwrap();
        let header = GuestRequestHeader::new(GuestRequestKind::Ping, body.len()).unwrap();
        let mut mislabeled = header.encode().to_vec();
        mislabeled.extend_from_slice(&body);
        let error = read_request(&mut mislabeled.as_slice()).await.unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("does not match"));
    }
}
