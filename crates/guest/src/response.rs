//! Bounded guest response framing. Every JSON response is measured without
//! allocation, admitted to a fail-fast slot and byte budget, then written
//! under a deadline.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use anastro_agent_proto::ExecEvent;
use anastro_agent_proto::guest::{
    BROWSER_PATH_MAX, GuestEvent, GuestRequestKind, SESSION_ID_MAX, frame_len, write_frame_sized,
};
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::time::Instant;

pub(crate) const ERROR_MESSAGE_MAX: usize = 512;

pub(crate) const GENERAL_RESPONSE_SLOTS: usize = 16;
pub(crate) const GENERAL_RESPONSE_BYTES: usize = 16 << 20;
pub(crate) const GENERAL_FRAME_MAX: usize = 1 << 20;

pub(crate) const MANAGEMENT_RESPONSE_SLOTS: usize = 4;
pub(crate) const CLOSE_RESPONSE_SLOTS: usize = 4;
pub(crate) const SMALL_RESPONSE_BYTES: usize = 64 << 10;
pub(crate) const SMALL_FRAME_MAX: usize = 4 << 10;

const RESPONSE_WRITE_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResponseClass {
    General,
    Close,
    Management,
}

impl ResponseClass {
    pub(crate) fn for_kind(kind: GuestRequestKind) -> Self {
        match kind {
            GuestRequestKind::Ping
            | GuestRequestKind::Signal
            | GuestRequestKind::Sync
            | GuestRequestKind::Shutdown => Self::Management,
            GuestRequestKind::Close => Self::Close,
            GuestRequestKind::WorkspaceRead
            | GuestRequestKind::WorkspaceReadBounded
            | GuestRequestKind::WorkspaceWrite
            | GuestRequestKind::WorkspaceRemove
            | GuestRequestKind::Exec
            | GuestRequestKind::AttachExec
            | GuestRequestKind::Terminal
            | GuestRequestKind::AttachTerminal
            | GuestRequestKind::WriteFile
            | GuestRequestKind::Browser => Self::General,
        }
    }
}

#[derive(Clone)]
struct ResponsePool {
    slots: Arc<tokio::sync::Semaphore>,
    bytes: Arc<tokio::sync::Semaphore>,
    max_frame: usize,
}

impl ResponsePool {
    fn new(slots: usize, bytes: usize, max_frame: usize) -> Self {
        assert!(slots > 0);
        assert!(bytes > 0 && bytes <= u32::MAX as usize);
        assert!(max_frame > 0);
        Self {
            slots: Arc::new(tokio::sync::Semaphore::new(slots)),
            bytes: Arc::new(tokio::sync::Semaphore::new(bytes)),
            max_frame,
        }
    }

    fn try_reserve(&self, json_len: usize) -> io::Result<ResponsePermit> {
        if json_len > self.max_frame {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "response frame too large",
            ));
        }
        // Charge both the serialized body and a conservative second wire
        // copy, including its prefix, before either can be allocated.
        let charge = json_len
            .checked_add(4)
            .and_then(|bytes| bytes.checked_mul(2))
            .and_then(|bytes| u32::try_from(bytes).ok())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "response too large"))?;
        let slot =
            self.slots.clone().try_acquire_owned().map_err(|_| {
                io::Error::new(io::ErrorKind::WouldBlock, "response slots are busy")
            })?;
        let bytes = self
            .bytes
            .clone()
            .try_acquire_many_owned(charge)
            .map_err(|_| io::Error::new(io::ErrorKind::WouldBlock, "response bytes are busy"))?;
        Ok(ResponsePermit {
            _slot: slot,
            _bytes: bytes,
        })
    }
}

struct ResponsePermit {
    _slot: tokio::sync::OwnedSemaphorePermit,
    _bytes: tokio::sync::OwnedSemaphorePermit,
}

#[derive(Clone)]
pub(crate) struct Responses {
    general: ResponsePool,
    close: ResponsePool,
    management: ResponsePool,
}

impl Default for Responses {
    fn default() -> Self {
        Self {
            general: ResponsePool::new(
                GENERAL_RESPONSE_SLOTS,
                GENERAL_RESPONSE_BYTES,
                GENERAL_FRAME_MAX,
            ),
            close: ResponsePool::new(CLOSE_RESPONSE_SLOTS, SMALL_RESPONSE_BYTES, SMALL_FRAME_MAX),
            management: ResponsePool::new(
                MANAGEMENT_RESPONSE_SLOTS,
                SMALL_RESPONSE_BYTES,
                SMALL_FRAME_MAX,
            ),
        }
    }
}

impl Responses {
    fn pool(&self, class: ResponseClass) -> &ResponsePool {
        match class {
            ResponseClass::General => &self.general,
            ResponseClass::Close => &self.close,
            ResponseClass::Management => &self.management,
        }
    }

    #[cfg(test)]
    pub(crate) fn available(&self, class: ResponseClass) -> (usize, usize) {
        let pool = self.pool(class);
        (
            pool.slots.available_permits(),
            pool.bytes.available_permits(),
        )
    }
}

enum Deadline {
    Absolute(Option<Instant>),
    PerFrame,
}

pub(crate) struct ResponseWriter<W> {
    inner: W,
    responses: Responses,
    class: ResponseClass,
    deadline: Deadline,
    write_timeout: Duration,
}

impl<W> ResponseWriter<W> {
    pub(crate) fn new(inner: W, responses: Responses) -> Self {
        Self {
            inner,
            responses,
            class: ResponseClass::General,
            deadline: Deadline::Absolute(None),
            write_timeout: RESPONSE_WRITE_TIMEOUT,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_timeout(mut self, timeout: Duration) -> Self {
        self.write_timeout = timeout;
        self.deadline = Deadline::Absolute(None);
        self
    }

    pub(crate) fn configure(&mut self, kind: GuestRequestKind) {
        self.class = ResponseClass::for_kind(kind);
        self.deadline = match kind {
            GuestRequestKind::Exec
            | GuestRequestKind::AttachExec
            | GuestRequestKind::Terminal
            | GuestRequestKind::AttachTerminal
            | GuestRequestKind::Browser => Deadline::PerFrame,
            _ => Deadline::Absolute(None),
        };
    }

    pub(crate) fn inner_mut(&mut self) -> &mut W {
        &mut self.inner
    }

    pub(crate) fn into_inner(self) -> W {
        self.inner
    }
}

impl<W: AsyncWrite + Unpin> ResponseWriter<W> {
    pub(crate) async fn write_event(&mut self, event: &GuestEvent) -> io::Result<()> {
        validate_event(event)?;
        let len = frame_len(event)?;
        let pool = self.responses.pool(self.class);
        let permit = pool.try_reserve(len)?;
        self.write_admitted(event, len, pool.max_frame, permit)
            .await
    }

    async fn write_admitted(
        &mut self,
        event: &GuestEvent,
        len: usize,
        max_frame: usize,
        permit: ResponsePermit,
    ) -> io::Result<()> {
        let deadline = match &mut self.deadline {
            Deadline::Absolute(deadline) => {
                *deadline.get_or_insert_with(|| Instant::now() + self.write_timeout)
            }
            Deadline::PerFrame => Instant::now() + self.write_timeout,
        };
        let result = tokio::time::timeout_at(
            deadline,
            write_frame_sized(&mut self.inner, event, len, max_frame),
        )
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "response write timed out"))?;
        drop(permit);
        result
    }

    pub(crate) async fn write_error(&mut self, message: &str) -> io::Result<()> {
        let message = bounded_error_slice(message);
        // Reserve the bounded string plus more than the fixed JSON envelope
        // before copying the message into its response-owned allocation.
        let admitted_len = message.len() + 64;
        let pool = self.responses.pool(self.class);
        let permit = pool.try_reserve(admitted_len)?;
        let event = GuestEvent::Error {
            message: message.to_owned(),
        };
        let len = frame_len(&event)?;
        debug_assert!(len <= admitted_len);
        self.write_admitted(&event, len, pool.max_frame, permit)
            .await
    }

    pub(crate) async fn write_workspace_chunk(&mut self, data: &[u8]) -> io::Result<()> {
        let encoded_len = data
            .len()
            .checked_add(2)
            .and_then(|len| len.checked_div(3))
            .and_then(|len| len.checked_mul(4))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "response too large"))?;
        let admitted_len = encoded_len
            .checked_add(64)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "response too large"))?;
        let pool = self.responses.pool(self.class);
        let permit = pool.try_reserve(admitted_len)?;
        let event = GuestEvent::WorkspaceDataChunk {
            data: data_encoding::BASE64.encode(data),
        };
        let len = frame_len(&event)?;
        debug_assert!(len <= admitted_len);
        self.write_admitted(&event, len, pool.max_frame, permit)
            .await
    }

    pub(crate) async fn shutdown(&mut self) -> io::Result<()> {
        self.inner.shutdown().await
    }
}

fn validate_event(event: &GuestEvent) -> io::Result<()> {
    let valid = match event {
        GuestEvent::Error { message } => message.len() <= ERROR_MESSAGE_MAX,
        GuestEvent::Exec(ExecEvent::Error { message }) => message.len() <= ERROR_MESSAGE_MAX,
        GuestEvent::Attached { session, .. } => session.len() <= SESSION_ID_MAX,
        GuestEvent::Browser { path } => path.len() <= BROWSER_PATH_MAX,
        _ => true,
    };
    valid
        .then_some(())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "response field too large"))
}

/// Copy at most the fixed error allowance. The slice is found before the
/// String allocation, so an oversized input never produces an oversized
/// intermediate response message.
#[cfg(test)]
pub(crate) fn bounded_error(message: &str) -> String {
    bounded_error_slice(message).to_owned()
}

fn bounded_error_slice(message: &str) -> &str {
    let mut end = message.len().min(ERROR_MESSAGE_MAX);
    while !message.is_char_boundary(end) {
        end -= 1;
    }
    &message[..end]
}

#[cfg(test)]
mod tests {
    use super::*;
    use anastro_agent_proto::guest::read_frame;
    use tokio::time::timeout;

    #[test]
    fn errors_are_sliced_before_allocation_and_stop_before_secrets() {
        let prefix = "x".repeat(ERROR_MESSAGE_MAX);
        let input = format!("{prefix}/private/workspace/SECRET_TOKEN");
        let bounded = bounded_error(&input);
        assert_eq!(bounded.len(), ERROR_MESSAGE_MAX);
        assert_eq!(bounded.capacity(), ERROR_MESSAGE_MAX);
        assert!(!bounded.contains("/private/workspace"));
        assert!(!bounded.contains("SECRET_TOKEN"));

        let unicode = "é".repeat(ERROR_MESSAGE_MAX);
        let bounded = bounded_error(&unicode);
        assert!(bounded.len() <= ERROR_MESSAGE_MAX);
        assert!(bounded.is_char_boundary(bounded.len()));
    }

    #[test]
    fn response_pools_are_separate_and_charge_two_copies_before_allocation() {
        let event = GuestEvent::Done;
        let len = frame_len(&event).unwrap();
        let charge = 2 * (len + 4);
        let responses = Responses {
            general: ResponsePool::new(1, charge, SMALL_FRAME_MAX),
            close: ResponsePool::new(1, charge, SMALL_FRAME_MAX),
            management: ResponsePool::new(1, charge, SMALL_FRAME_MAX),
        };

        let general = responses.general.try_reserve(len).unwrap();
        assert_eq!(responses.available(ResponseClass::General), (0, 0));
        assert!(matches!(
            responses.general.try_reserve(len),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock
        ));
        assert_eq!(responses.available(ResponseClass::Close), (1, charge));
        assert_eq!(responses.available(ResponseClass::Management), (1, charge));
        drop(general);
        assert_eq!(responses.available(ResponseClass::General), (1, charge));
    }

    #[tokio::test]
    async fn timeout_disconnect_and_abort_release_every_response_permit() {
        let responses = Responses::default();
        let full = responses.available(ResponseClass::General);
        let event = GuestEvent::WorkspaceDataChunk {
            data: "x".repeat(64 << 10),
        };

        let (_reader, writer) = tokio::io::duplex(1);
        let mut writer =
            ResponseWriter::new(writer, responses.clone()).with_timeout(Duration::from_millis(20));
        writer.configure(GuestRequestKind::WorkspaceReadBounded);
        let error = writer.write_event(&event).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(responses.available(ResponseClass::General), full);

        let (reader, writer) = tokio::io::duplex(1);
        drop(reader);
        let mut writer = ResponseWriter::new(writer, responses.clone());
        writer.configure(GuestRequestKind::WorkspaceReadBounded);
        assert!(writer.write_event(&event).await.is_err());
        assert_eq!(responses.available(ResponseClass::General), full);

        let (_reader, writer) = tokio::io::duplex(1);
        let mut writer = ResponseWriter::new(writer, responses.clone());
        writer.configure(GuestRequestKind::WorkspaceReadBounded);
        let task = tokio::spawn(async move { writer.write_event(&event).await });
        timeout(Duration::from_secs(1), async {
            while responses.available(ResponseClass::General).0 == full.0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(responses.available(ResponseClass::General), full);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn real_listener_blocked_filesystem_frame_cannot_take_management_egress() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("response.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let responses = Responses::default();
        let general_full = responses.available(ResponseClass::General);
        let management_full = responses.available(ResponseClass::Management);

        let blocked_client = tokio::net::UnixStream::connect(&path).await.unwrap();
        let (blocked_server, _) = listener.accept().await.unwrap();
        let mut blocked = ResponseWriter::new(blocked_server, responses.clone());
        blocked.configure(GuestRequestKind::WorkspaceReadBounded);
        let blocked_task = tokio::spawn(async move {
            blocked
                .write_event(&GuestEvent::WorkspaceDataChunk {
                    data: "x".repeat(GENERAL_FRAME_MAX / 2),
                })
                .await
        });
        timeout(Duration::from_secs(1), async {
            while responses.available(ResponseClass::General).0 == general_full.0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("filesystem frame reaches socket backpressure");

        let mut management_client = tokio::net::UnixStream::connect(&path).await.unwrap();
        let (management_server, _) = listener.accept().await.unwrap();
        let mut management = ResponseWriter::new(management_server, responses.clone());
        management.configure(GuestRequestKind::Ping);
        management.write_event(&GuestEvent::Done).await.unwrap();
        assert!(matches!(
            timeout(
                Duration::from_secs(1),
                read_frame::<GuestEvent>(&mut management_client)
            )
            .await
            .unwrap()
            .unwrap(),
            Some(GuestEvent::Done)
        ));
        assert_eq!(
            responses.available(ResponseClass::Management),
            management_full
        );

        drop(blocked_client);
        assert!(blocked_task.await.unwrap().is_err());
        assert_eq!(responses.available(ResponseClass::General), general_full);
    }
}
