//! The host agent and the guest agent (`anastro-guest`, PID 1's first child in
//! every microVM). The guest agent listens on vsock port [`VSOCK_PORT`]; each
//! connection carries one request, as a length-prefixed JSON frame (u32 big
//! endian, then the JSON), and then frames of the response.

use serde::{Deserialize, Serialize};

use crate::ExecRequest;

pub const VSOCK_PORT: u32 = 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GuestRequest {
    /// Answered by one [`GuestEvent::Ready`].
    Ping,
    /// Answered by [`GuestEvent::Exec`] frames until its exit. The host agent
    /// may send [`GuestRequest::Signal`] frames on the same connection.
    Exec(ExecRequest),
    Signal { signal: i32 },
    /// A login shell on a PTY: then raw bytes both ways. The host agent sends
    /// window sizes as `\x1b[8;<rows>;<cols>t` in its byte stream.
    Terminal { rows: u16, cols: u16 },
    /// Flush every filesystem (`syncfs`), for checkpoints (§13.7).
    Sync,
    /// Power off cleanly.
    Shutdown,
}

/// Tagged by `event`, not `type`: [`crate::ExecEvent`] has a `type` of its own.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum GuestEvent {
    Ready { version: String },
    Exec(crate::ExecEvent),
    Done,
    Error { message: String },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ExecEvent;

    #[test]
    fn frames_round_trip() {
        let event = GuestEvent::Exec(ExecEvent::Stdout {
            data: "hi\n".into(),
        });
        let json = serde_json::to_string(&event).unwrap();
        assert_eq!(json, r#"{"event":"exec","type":"stdout","data":"hi\n"}"#);
        assert!(matches!(
            serde_json::from_str(&json).unwrap(),
            GuestEvent::Exec(ExecEvent::Stdout { data }) if data == "hi\n"
        ));
        let req = GuestRequest::Exec(crate::ExecRequest {
            command: "true".into(),
            env: Default::default(),
            cwd: None,
            timeout_secs: None,
        });
        let json = serde_json::to_string(&req).unwrap();
        assert!(matches!(
            serde_json::from_str(&json).unwrap(),
            GuestRequest::Exec(_)
        ));
    }
}
