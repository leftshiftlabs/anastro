//! Sessions (§9.6): the guest agent keeps each command and terminal by ID,
//! apart from the host agent's connection to it, with what it printed. A
//! connection that ends (a live move resets them all) leaves it running; the
//! host agent on the machine's new host attaches by ID with the offsets it
//! got to, and the output goes on from there: nothing is lost, sent twice or
//! run again.
//!
//! Each stream's offset counts the bytes it printed. Buffers are bounded: an
//! exec keeps its last [`EXEC_BUFFER`] bytes of output, a terminal its last
//! [`TERMINAL_BUFFER`], and all sessions share [`RETAINED_OUTPUT_LIMIT`].
//! Output reserves aggregate capacity before entering a log and returns it
//! when its chunk leaves. While a host is attached and that far behind, the
//! command waits to write, as on a pipe; while none is, the oldest output
//! goes, and a host attaching later is told where what's kept starts.
//! A session without a host is kept for [`KEEP_DETACHED`]: a command or shell
//! still running then is killed. One that ended is dropped [`KEEP_ENDED`]
//! after it ended or its host went, whichever is later. Lifetime permits cap
//! each persistent class and stay with the session until its complete
//! contained process tree is empty.
//!
//! Portable, so the host agent's and `apid`'s tests run the same sessions
//! behind their stand-in guests.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use anastro_agent_proto::ExecEvent;
use anastro_agent_proto::guest::{
    GuestEvent, GuestRequest, GuestRequestKind, MAX_CONTROL_REQUEST, read_request_body,
    read_request_header, write_frame,
};
#[cfg(test)]
use anastro_agent_proto::guest::{read_frame, write_request};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, watch};

use crate::response::ResponseWriter;
use crate::term::{Input, InputFilter};

pub const EXEC_BUFFER: usize = 4 << 20;
pub const TERMINAL_BUFFER: usize = 1 << 20;
pub const RETAINED_OUTPUT_LIMIT: usize = 32 << 20;
pub const EXEC_SESSION_LIMIT: usize = 24;
pub const TERMINAL_SESSION_LIMIT: usize = 8;
pub const BROWSER_SESSION_LIMIT: usize = 8;
pub const CHILD_PROCESS_LIMIT: usize = EXEC_SESSION_LIMIT + TERMINAL_SESSION_LIMIT;
pub const PERSISTENT_DESCRIPTOR_LIMIT: usize = 80;
pub const ENDED_SESSION_LIMIT: usize = 32;
pub const SESSION_ENTRY_LIMIT: usize = CHILD_PROCESS_LIMIT + ENDED_SESSION_LIMIT;
pub const SESSION_ID_LIMIT: usize = 64;
pub const KEEP_DETACHED: Duration = Duration::from_secs(600);
pub const KEEP_ENDED: Duration = Duration::from_secs(60);

const EXEC_DESCRIPTORS: usize = 2;
const TERMINAL_DESCRIPTORS: usize = 2;
const BROWSER_DESCRIPTORS: usize = 1;

pub const STDOUT: usize = 0;
pub const STDERR: usize = 1;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What runs in a session, as its driver started it.
pub trait Control: Send + Sync {
    /// To its process group.
    fn signal(&self, signal: i32) -> Result<(), String>;
    /// End it: an exec's contained tree is killed, a terminal hung up.
    fn close(&self);
    /// A terminal's keystrokes.
    fn write<'a>(&'a self, _bytes: &'a [u8]) -> BoxFuture<'a, io::Result<()>> {
        Box::pin(async { Ok(()) })
    }
    fn resize(&self, _rows: u16, _cols: u16) {}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Exec,
    Terminal,
}

/// How a session ended: an exec's last events (a timeout's error, then its
/// exit), or a terminal's shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    Exec(Vec<ExecEvent>),
    Terminal,
}

/// What an attachment sends next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    Output {
        stream: usize,
        data: Vec<u8>,
    },
    /// Bytes of each stream dropped before they were sent.
    Lost([u64; 2]),
    End(End),
}

/// The sessions in a machine.
#[derive(Clone)]
pub struct Sessions {
    inner: Arc<SessionsInner>,
    ids: Arc<AtomicU64>,
    /// Output kept for an exec and for a terminal.
    buffers: (usize, usize),
}

struct SessionsInner {
    map: Mutex<HashMap<String, Arc<Session>>>,
    shutting_down: AtomicBool,
    resources: Arc<Mutex<ResourceUse>>,
    output: Arc<tokio::sync::Semaphore>,
    output_limit: usize,
}

#[derive(Default)]
struct ResourceUse {
    execs: usize,
    terminals: usize,
    browsers: usize,
    children: usize,
    descriptors: usize,
}

#[derive(Clone, Copy)]
enum PersistentKind {
    Exec,
    Terminal,
    Browser,
}

pub struct BrowserPermit {
    _permit: PersistentPermit,
}

struct PersistentPermit {
    resources: Arc<Mutex<ResourceUse>>,
    kind: PersistentKind,
    descriptors: usize,
    child: bool,
}

impl Drop for PersistentPermit {
    fn drop(&mut self) {
        let mut use_ = self.resources.lock().expect("session resources");
        match self.kind {
            PersistentKind::Exec => use_.execs -= 1,
            PersistentKind::Terminal => use_.terminals -= 1,
            PersistentKind::Browser => use_.browsers -= 1,
        }
        if self.child {
            use_.children -= 1;
        }
        use_.descriptors -= self.descriptors;
    }
}

fn valid_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= SESSION_ID_LIMIT
        && bytes.first().is_some_and(u8::is_ascii_alphanumeric)
        && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

impl Default for Sessions {
    fn default() -> Self {
        Self::with_buffers(EXEC_BUFFER, TERMINAL_BUFFER)
    }
}

impl Sessions {
    pub fn with_buffers(exec: usize, terminal: usize) -> Self {
        Self::with_output_limit(exec, terminal, RETAINED_OUTPUT_LIMIT)
    }

    fn with_output_limit(exec: usize, terminal: usize, output_limit: usize) -> Self {
        assert!(exec > 0);
        assert!(terminal > 0);
        assert!(output_limit > 0 && output_limit <= u32::MAX as usize);
        Self {
            inner: Arc::new(SessionsInner {
                map: Mutex::default(),
                shutting_down: AtomicBool::new(false),
                resources: Arc::default(),
                output: Arc::new(tokio::sync::Semaphore::new(output_limit)),
                output_limit,
            }),
            ids: Arc::default(),
            buffers: (exec, terminal),
        }
    }

    #[cfg(test)]
    fn with_test_limits(exec: usize, terminal: usize, output: usize) -> Self {
        Self::with_output_limit(exec, terminal, output)
    }

    /// An ID for a request that brought none.
    pub fn new_id(&self) -> String {
        format!("guest-{}", self.ids.fetch_add(1, Ordering::Relaxed))
    }

    fn acquire(&self, kind: PersistentKind) -> Result<PersistentPermit, String> {
        let (class, descriptors, child) = match kind {
            PersistentKind::Exec => (EXEC_SESSION_LIMIT, EXEC_DESCRIPTORS, true),
            PersistentKind::Terminal => (TERMINAL_SESSION_LIMIT, TERMINAL_DESCRIPTORS, true),
            PersistentKind::Browser => (BROWSER_SESSION_LIMIT, BROWSER_DESCRIPTORS, false),
        };
        let mut use_ = self.inner.resources.lock().expect("session resources");
        let in_class = match kind {
            PersistentKind::Exec => use_.execs,
            PersistentKind::Terminal => use_.terminals,
            PersistentKind::Browser => use_.browsers,
        };
        if in_class >= class
            || (child && use_.children >= CHILD_PROCESS_LIMIT)
            || use_.descriptors + descriptors > PERSISTENT_DESCRIPTOR_LIMIT
        {
            return Err("guest persistent session limit reached; retry later".into());
        }
        match kind {
            PersistentKind::Exec => use_.execs += 1,
            PersistentKind::Terminal => use_.terminals += 1,
            PersistentKind::Browser => use_.browsers += 1,
        }
        if child {
            use_.children += 1;
        }
        use_.descriptors += descriptors;
        drop(use_);
        Ok(PersistentPermit {
            resources: self.inner.resources.clone(),
            kind,
            descriptors,
            child,
        })
    }

    /// Reserve one persistent browser connection before opening its socket.
    pub fn acquire_browser(&self) -> Result<BrowserPermit, String> {
        if self.inner.shutting_down.load(Ordering::Acquire) {
            return Err("guest is shutting down".into());
        }
        self.acquire(PersistentKind::Browser)
            .map(|permit| BrowserPermit { _permit: permit })
    }

    /// Start session `id` with what `spawn` starts, unless there's one by
    /// that ID already.
    pub fn start<T>(
        &self,
        id: &str,
        kind: Kind,
        spawn: impl FnOnce() -> Result<(Arc<dyn Control>, T), String>,
    ) -> Result<(Arc<Session>, T), String> {
        if !valid_id(id) {
            return Err("invalid session identifier".into());
        }
        let mut map = self.inner.map.lock().expect("sessions");
        if self.inner.shutting_down.load(Ordering::Acquire) {
            return Err("guest is shutting down".into());
        }
        if map.contains_key(id) {
            return Err("session already exists and is not started again".into());
        }
        if map.len() >= SESSION_ENTRY_LIMIT {
            return Err("guest session table limit reached; retry later".into());
        }
        let persistent_kind = match kind {
            Kind::Exec => PersistentKind::Exec,
            Kind::Terminal => PersistentKind::Terminal,
        };
        let permit = self.acquire(persistent_kind)?;
        let (control, t) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(spawn))
            .map_err(|_| "session spawn failed".to_owned())??;
        let cap = match kind {
            Kind::Exec => self.buffers.0,
            Kind::Terminal => self.buffers.1,
        };
        let session = Arc::new(Session::new(
            id.to_owned(),
            kind,
            control,
            cap,
            permit,
            Arc::downgrade(&self.inner),
        ));
        map.insert(id.to_owned(), session.clone());
        Ok((session, t))
    }

    pub fn get(&self, id: &str) -> Option<Arc<Session>> {
        valid_id(id)
            .then(|| self.inner.map.lock().expect("sessions").get(id).cloned())
            .flatten()
    }

    pub fn len(&self) -> usize {
        self.inner.map.lock().expect("sessions").len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// To every running exec's process group.
    pub fn signal_execs(&self, signal: i32) -> Result<(), String> {
        let execs: Vec<_> = self
            .inner
            .map
            .lock()
            .expect("sessions")
            .values()
            .filter(|s| s.kind == Kind::Exec && s.running())
            .cloned()
            .collect();
        let mut result = Ok(());
        for s in execs {
            if let Err(e) = s.control.signal(signal) {
                result = Err(e);
            }
        }
        result
    }

    /// End a session; false if there's none.
    pub fn close(&self, id: &str) -> bool {
        let Some(s) = self.get(id) else {
            return false;
        };
        s.clear_output();
        s.close();
        true
    }

    pub fn close_all(&self) {
        let sessions: Vec<_> = self
            .inner
            .map
            .lock()
            .expect("sessions")
            .values()
            .cloned()
            .collect();
        for session in sessions {
            session.clear_output();
            session.close();
        }
    }

    /// Stop admission and close every session that was admitted before the
    /// transition. Holding the map lock makes the boundary exact.
    pub fn begin_shutdown(&self) {
        let sessions = {
            let map = self.inner.map.lock().expect("sessions");
            self.inner.shutting_down.store(true, Ordering::Release);
            map.values().cloned().collect::<Vec<_>>()
        };
        for session in sessions {
            session.clear_output();
            session.close();
        }
    }

    /// Wait for every current session driver to kill and reap its process
    /// tree. Call after [`Self::begin_shutdown`] when the agent is shutting
    /// down.
    pub async fn wait_all(&self) {
        let sessions: Vec<_> = self
            .inner
            .map
            .lock()
            .expect("sessions")
            .values()
            .cloned()
            .collect();
        for session in sessions {
            session.wait_ended().await;
        }
    }

    /// Drop the ended sessions no host came back for, and end the running
    /// ones none came back for in time.
    pub fn sweep(&self, now: Instant) {
        let mut close = Vec::new();
        self.inner.map.lock().expect("sessions").retain(|_, s| {
            let st = s.state.lock().expect("session");
            let Some(detached) = st.detached_at.filter(|_| st.attachment == 0) else {
                return true;
            };
            match st.ended_at {
                Some(ended) => now.saturating_duration_since(detached.max(ended)) < KEEP_ENDED,
                None => {
                    if now.saturating_duration_since(detached) >= KEEP_DETACHED && !st.closing {
                        close.push(s.clone());
                    }
                    true
                }
            }
        });
        for s in close {
            s.clear_output();
            s.close();
        }
    }
}

impl SessionsInner {
    fn ended(&self) {
        let mut map = self.map.lock().expect("sessions");
        let mut ended: Vec<_> = map
            .iter()
            .filter_map(|(id, session)| {
                let state = session.state.lock().expect("session");
                state
                    .ended_at
                    .map(|ended| (ended, id.clone(), state.attachment == 0))
            })
            .collect();
        if ended.len() <= ENDED_SESSION_LIMIT {
            return;
        }
        ended.sort_by_key(|(at, _, detached)| (!*detached, *at));
        let remove = ended.len() - ENDED_SESSION_LIMIT;
        for (_, id, _) in ended.into_iter().take(remove) {
            map.remove(&id);
        }
    }
}

pub struct Session {
    pub id: String,
    pub kind: Kind,
    control: Arc<dyn Control>,
    cap: usize,
    permit: Mutex<Option<PersistentPermit>>,
    owner: Weak<SessionsInner>,
    state: Mutex<State>,
    /// Bumped on any change: output, an end, an attachment coming or going.
    changed: watch::Sender<()>,
}

struct State {
    log: VecDeque<Chunk>,
    /// The sequence number of the log's first chunk.
    first: u64,
    kept: usize,
    /// Bytes each stream printed.
    end: [u64; 2],
    /// Where what's kept of each stream starts.
    kept_from: [u64; 2],
    ended: Option<End>,
    ended_at: Option<Instant>,
    /// The attachment that has it (0: none), and how many it has had.
    attachment: u64,
    attachments: u64,
    /// What the current attachment has sent.
    sent: [u64; 2],
    detached_at: Option<Instant>,
    closing: bool,
}

struct Chunk {
    stream: usize,
    at: u64,
    data: Vec<u8>,
    _output: tokio::sync::OwnedSemaphorePermit,
}

impl State {
    fn evict(&mut self, bytes: usize) {
        let target = self.kept.saturating_sub(bytes);
        while self.kept > target && !self.log.is_empty() {
            let c = self.log.pop_front().expect("not empty");
            self.first += 1;
            self.kept -= c.data.len();
            self.kept_from[c.stream] = c.at + c.data.len() as u64;
        }
    }

    fn append(
        &mut self,
        stream: usize,
        data: Vec<u8>,
        output: tokio::sync::OwnedSemaphorePermit,
        cap: usize,
    ) {
        let len = data.len();
        self.log.push_back(Chunk {
            stream,
            at: self.end[stream],
            data,
            _output: output,
        });
        self.end[stream] += len as u64;
        self.kept += len;
        if self.kept > cap {
            self.evict(self.kept - cap);
        }
    }

    fn unsent(&self) -> u64 {
        (0..2)
            .map(|i| self.end[i].saturating_sub(self.sent[i]))
            .sum()
    }

    fn evict_ended_output_sent_to_attachment(&mut self) {
        if self.ended.is_none() {
            return;
        }
        while self
            .log
            .front()
            .is_some_and(|chunk| chunk.at + chunk.data.len() as u64 <= self.sent[chunk.stream])
        {
            let chunk = self.log.pop_front().expect("front exists");
            self.first += 1;
            self.kept -= chunk.data.len();
            self.kept_from[chunk.stream] = chunk.at + chunk.data.len() as u64;
        }
    }
}

impl Session {
    fn new(
        id: String,
        kind: Kind,
        control: Arc<dyn Control>,
        cap: usize,
        permit: PersistentPermit,
        owner: Weak<SessionsInner>,
    ) -> Self {
        Self {
            id,
            kind,
            control,
            cap,
            permit: Mutex::new(Some(permit)),
            owner,
            state: Mutex::new(State {
                log: VecDeque::new(),
                first: 0,
                kept: 0,
                end: [0; 2],
                kept_from: [0; 2],
                ended: None,
                ended_at: None,
                attachment: 0,
                attachments: 0,
                sent: [0; 2],
                detached_at: Some(Instant::now()),
                closing: false,
            }),
            changed: watch::Sender::new(()),
        }
    }

    pub fn control(&self) -> &Arc<dyn Control> {
        &self.control
    }

    pub fn running(&self) -> bool {
        self.state.lock().expect("session").ended.is_none()
    }

    async fn wait_ended(&self) {
        loop {
            let mut changed = self.changed.subscribe();
            if !self.running() {
                return;
            }
            let _ = changed.changed().await;
        }
    }

    /// Starts closing once. The session stays addressable until its normal
    /// retention expires, so repeated Close requests keep returning Done
    /// without calling the process or PTY control again.
    fn close(&self) {
        let close = {
            let mut state = self.state.lock().expect("session");
            if state.closing || state.ended.is_some() {
                false
            } else {
                state.closing = true;
                true
            }
        };
        if close {
            self.control.close();
        }
    }

    /// Bytes each stream has printed.
    pub fn printed(&self) -> [u64; 2] {
        self.state.lock().expect("session").end
    }

    fn bump(&self) {
        self.changed.send_replace(());
    }

    /// Output: kept, and sent to the host attached. With one attached and a
    /// buffer's worth behind, this waits for it.
    pub async fn push(&self, stream: usize, data: Vec<u8>) {
        if data.is_empty() {
            return;
        }
        let output_limit = self
            .owner
            .upgrade()
            .map_or(RETAINED_OUTPUT_LIMIT, |owner| owner.output_limit);
        for data in data.chunks(self.cap.min(output_limit)) {
            let data = data.to_vec();
            let len = data.len();
            let mut data = Some(data);
            loop {
                let mut rx = self.changed.subscribe();
                let output = {
                    let Some(owner) = self.owner.upgrade() else {
                        return;
                    };
                    let blocked = {
                        let mut s = self.state.lock().expect("session");
                        let unsent = s.unsent();
                        let blocked = s.attachment != 0
                            && unsent != 0
                            && unsent + len as u64 > self.cap as u64;
                        if !blocked {
                            let overflow = (s.kept + len).saturating_sub(self.cap);
                            if overflow > 0 {
                                s.evict(overflow);
                            }
                        }
                        blocked
                    };
                    if blocked {
                        let _ = rx.changed().await;
                        continue;
                    }
                    owner
                        .output
                        .clone()
                        .acquire_many_owned(len as u32)
                        .await
                        .expect("output budget is never closed")
                };
                let appended = {
                    let mut s = self.state.lock().expect("session");
                    let unsent = s.unsent();
                    if s.attachment == 0 || unsent == 0 || unsent + len as u64 <= self.cap as u64 {
                        s.append(
                            stream,
                            data.take().expect("not yet pushed"),
                            output,
                            self.cap,
                        );
                        true
                    } else {
                        false
                    }
                };
                if appended {
                    break;
                }
                let _ = rx.changed().await;
            }
            self.bump();
        }
    }

    pub fn end(&self, end: End) {
        {
            let mut s = self.state.lock().expect("session");
            if s.ended.is_some() {
                return;
            }
            s.ended = Some(end);
            s.ended_at = Some(Instant::now());
        }
        // The driver calls `end` only after the child is reaped and its
        // output pumps and descriptors have been cleaned up.
        self.permit.lock().expect("session permit").take();
        self.bump();
        if let Some(owner) = self.owner.upgrade() {
            owner.ended();
        }
    }

    fn clear_output(&self) {
        let mut s = self.state.lock().expect("session");
        let kept = s.kept;
        s.evict(kept);
        drop(s);
        self.bump();
    }

    /// Take the session for a connection, from these offsets (or where
    /// what's kept starts, if that's later): the last attachment gets no
    /// more.
    pub fn attach(self: &Arc<Self>, from: [u64; 2]) -> Attachment {
        let (id, pos, next) = {
            let mut s = self.state.lock().expect("session");
            s.attachments += 1;
            let id = s.attachments;
            s.attachment = id;
            s.detached_at = None;
            let pos = [0, 1].map(|i| from[i].clamp(s.kept_from[i], s.end[i]));
            s.sent = pos;
            let skip = s
                .log
                .iter()
                .position(|c| c.at + c.data.len() as u64 > pos[c.stream])
                .unwrap_or(s.log.len());
            (id, pos, s.first + skip as u64)
        };
        self.bump();
        Attachment {
            session: self.clone(),
            id,
            start: pos,
            pos,
            next,
            done: false,
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let state = self.state.lock().expect("session");
        if state.ended.is_none() && !state.closing {
            drop(state);
            self.control.close();
        }
    }
}

/// A connection's hold on a session. Dropping it leaves the session without
/// a host.
pub struct Attachment {
    session: Arc<Session>,
    id: u64,
    start: [u64; 2],
    pos: [u64; 2],
    /// The sequence number of the next chunk to look at.
    next: u64,
    done: bool,
}

impl Attachment {
    /// Where its output starts.
    pub fn start(&self) -> [u64; 2] {
        self.start
    }

    /// Up to where it has handed output out.
    pub fn position(&self) -> [u64; 2] {
        self.pos
    }

    pub fn session(&self) -> &Arc<Session> {
        &self.session
    }

    /// What to send next, once there's something; `None` once another
    /// attachment has the session, or after its end. Asking for the next
    /// says the last was sent.
    pub async fn next(&mut self) -> Option<Item> {
        loop {
            let mut rx = self.session.changed.subscribe();
            let mut bump = false;
            let item = {
                let mut s = self.session.state.lock().expect("session");
                if s.attachment != self.id || self.done {
                    return None;
                }
                if s.sent != self.pos {
                    s.sent = self.pos;
                    s.evict_ended_output_sent_to_attachment();
                    self.next = self.next.max(s.first);
                    bump = true;
                }
                let lost = [0, 1].map(|i| s.kept_from[i].saturating_sub(self.pos[i]));
                self.next = self.next.max(s.first);
                if lost != [0, 0] {
                    self.pos = [0, 1].map(|i| self.pos[i].max(s.kept_from[i]));
                    s.sent = self.pos;
                    Some(Item::Lost(lost))
                } else {
                    let mut item = None;
                    while let Some(c) = s.log.get((self.next - s.first) as usize) {
                        self.next += 1;
                        let end = c.at + c.data.len() as u64;
                        if end <= self.pos[c.stream] {
                            continue;
                        }
                        let from = self.pos[c.stream].saturating_sub(c.at) as usize;
                        self.pos[c.stream] = end;
                        item = Some(Item::Output {
                            stream: c.stream,
                            data: c.data[from..].to_vec(),
                        });
                        break;
                    }
                    if item.is_none()
                        && let Some(end) = &s.ended
                    {
                        self.done = true;
                        item = Some(Item::End(end.clone()));
                    }
                    item
                }
            };
            if bump {
                self.session.bump();
            }
            if item.is_some() {
                return item;
            }
            let _ = rx.changed().await;
        }
    }

    /// Resolves once another attachment has the session.
    pub fn evicted(&self) -> impl Future<Output = ()> + Send + 'static {
        let (session, id) = (self.session.clone(), self.id);
        async move {
            loop {
                let mut rx = session.changed.subscribe();
                if session.state.lock().expect("session").attachment != id {
                    return;
                }
                let _ = rx.changed().await;
            }
        }
    }
}

impl Drop for Attachment {
    fn drop(&mut self) {
        let mut s = self.session.state.lock().expect("session");
        if s.attachment == self.id {
            s.attachment = 0;
            s.detached_at = Some(Instant::now());
            drop(s);
            self.session.bump();
        }
    }
}

/// An exec's attachment on a connection: its output as frames until it ends,
/// and signals from the host to its process group. `legacy` (an exec that
/// came without a session): no [`GuestEvent::Attached`], and the host
/// hanging up kills it.
enum SessionWriter<W> {
    Plain(W),
    Bounded(ResponseWriter<W>),
}

impl<W: AsyncWrite + Unpin> SessionWriter<W> {
    async fn write_event(&mut self, event: &GuestEvent) -> io::Result<()> {
        match self {
            Self::Plain(writer) => write_frame(writer, event).await,
            Self::Bounded(writer) => writer.write_event(event).await,
        }
    }

    fn inner_mut(&mut self) -> &mut W {
        match self {
            Self::Plain(writer) => writer,
            Self::Bounded(writer) => writer.inner_mut(),
        }
    }
}

pub async fn serve_exec<R, W>(att: Attachment, r: R, w: W, legacy: bool) -> io::Result<()>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin,
{
    serve_exec_with(att, r, SessionWriter::Plain(w), legacy).await
}

pub(crate) async fn serve_exec_bounded<R, W>(
    att: Attachment,
    r: R,
    w: ResponseWriter<W>,
    legacy: bool,
) -> io::Result<()>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin,
{
    serve_exec_with(att, r, SessionWriter::Bounded(w), legacy).await
}

async fn serve_exec_with<R, W>(
    mut att: Attachment,
    mut r: R,
    mut w: SessionWriter<W>,
    legacy: bool,
) -> io::Result<()>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin,
{
    let session = att.session().clone();
    if !legacy {
        let [stdout, stderr] = att.start();
        let attached = GuestEvent::Attached {
            session: session.id.clone(),
            stdout,
            stderr,
        };
        w.write_event(&attached).await?;
    }
    // Frames from the host, read apart from the select below: a frame read
    // can't be cancelled halfway.
    let (ftx, mut frames) = mpsc::channel(8);
    let reader = tokio::spawn(async move {
        loop {
            let frame = match read_request_header(&mut r).await {
                Ok(Some(header))
                    if header.kind() == GuestRequestKind::Signal
                        && header.body_len() <= MAX_CONTROL_REQUEST =>
                {
                    read_request_body(&mut r, header).await.map(Some)
                }
                Ok(Some(header)) => Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "only signal requests are valid on an exec connection, got {:?}",
                        header.kind()
                    ),
                )),
                Ok(None) => Ok(None),
                Err(error) => Err(error),
            };
            let end = !matches!(frame, Ok(Some(_)));
            if ftx.send(frame).await.is_err() || end {
                break;
            }
        }
    });
    let evicted = att.evicted();
    tokio::pin!(evicted);
    let result = async {
        loop {
            let (events, last) = tokio::select! {
                item = att.next() => match item {
                    None => return Ok(()),
                    Some(Item::Output { stream, data }) => {
                        let data = String::from_utf8_lossy(&data).into_owned();
                        let ev = if stream == STDERR {
                            ExecEvent::Stderr { data }
                        } else {
                            ExecEvent::Stdout { data }
                        };
                        (vec![ev], false)
                    }
                    Some(Item::Lost([stdout, stderr])) => (vec![ExecEvent::Lost { stdout, stderr }], false),
                    Some(Item::End(End::Exec(events))) => (events, true),
                    Some(Item::End(End::Terminal)) => (vec![], true),
                },
                Some(frame) = frames.recv() => match frame {
                    Ok(Some(GuestRequest::Signal { signal })) => match session.control.signal(signal) {
                        Ok(()) => continue,
                        Err(_) => (vec![ExecEvent::Error { message: "signal failed".into() }], false),
                    },
                    Ok(Some(_)) => continue,
                    // The host went. A live move resets every connection;
                    // its next host attaches again.
                    Ok(None) | Err(_) => {
                        if legacy {
                            session.close();
                        }
                        return Ok(());
                    }
                },
            };
            for ev in events {
                let frame = GuestEvent::Exec(ev);
                tokio::select! {
                    written = w.write_event(&frame) => written?,
                    () = &mut evicted => return Ok(()),
                }
            }
            if last {
                return Ok(());
            }
        }
    }
    .await;
    reader.abort();
    result
}

/// A terminal's attachment on a connection: raw bytes both ways, window
/// sizes in band ([`crate::term`]). `legacy`: no [`GuestEvent::Attached`],
/// and the host hanging up ends it.
pub async fn serve_terminal<R, W>(att: Attachment, r: R, w: W, legacy: bool) -> io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    serve_terminal_with(att, r, SessionWriter::Plain(w), legacy).await
}

pub(crate) async fn serve_terminal_bounded<R, W>(
    att: Attachment,
    r: R,
    w: ResponseWriter<W>,
    legacy: bool,
) -> io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    serve_terminal_with(att, r, SessionWriter::Bounded(w), legacy).await
}

async fn serve_terminal_with<R, W>(
    mut att: Attachment,
    mut r: R,
    mut w: SessionWriter<W>,
    legacy: bool,
) -> io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let session = att.session().clone();
    if !legacy {
        let attached = GuestEvent::Attached {
            session: session.id.clone(),
            stdout: att.start()[STDOUT],
            stderr: 0,
        };
        w.write_event(&attached).await?;
    }
    let control = session.control.clone();
    let input = async move {
        let mut filter = InputFilter::default();
        let mut buf = vec![0; 16 << 10];
        loop {
            let n = match r.read(&mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(n) => n,
            };
            for item in filter.push(&buf[..n]) {
                match item {
                    Input::Bytes(b) => {
                        if control.write(&b).await.is_err() {
                            return;
                        }
                    }
                    Input::Resize(s) => control.resize(s.rows, s.cols),
                }
            }
        }
    };
    let evicted = att.evicted();
    let output = async {
        loop {
            match att.next().await {
                Some(Item::Output { data, .. }) => {
                    w.inner_mut().write_all(&data).await?;
                    w.inner_mut().flush().await?;
                }
                Some(Item::Lost(_)) => {}
                Some(Item::End(_)) | None => return io::Result::Ok(()),
            }
        }
    };
    tokio::select! {
        () = input => {
            if legacy {
                session.close();
            }
        }
        written = output => written?,
        () = evicted => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::response::{ResponseWriter, Responses};

    fn response_writer<W>(writer: W, kind: GuestRequestKind) -> ResponseWriter<W> {
        let mut writer = ResponseWriter::new(writer, Responses::default());
        writer.configure(kind);
        writer
    }

    /// A command that records its signals and closes.
    #[derive(Default)]
    struct Fake {
        signals: Mutex<Vec<i32>>,
        closed: Mutex<bool>,
        typed: Mutex<Vec<u8>>,
    }

    impl Control for Fake {
        fn signal(&self, signal: i32) -> Result<(), String> {
            self.signals.lock().unwrap().push(signal);
            Ok(())
        }
        fn close(&self) {
            *self.closed.lock().unwrap() = true;
        }
        fn write<'a>(&'a self, bytes: &'a [u8]) -> BoxFuture<'a, io::Result<()>> {
            self.typed.lock().unwrap().extend_from_slice(bytes);
            Box::pin(async { Ok(()) })
        }
    }

    fn exec(sessions: &Sessions, id: &str) -> (Arc<Session>, Arc<Fake>) {
        let fake = Arc::new(Fake::default());
        let (s, ()) = sessions
            .start(id, Kind::Exec, || {
                Ok((fake.clone() as Arc<dyn Control>, ()))
            })
            .unwrap();
        (s, fake)
    }

    #[test]
    fn repeated_session_close_calls_the_control_once() {
        struct CountingClose(AtomicU64);

        impl Control for CountingClose {
            fn signal(&self, _signal: i32) -> Result<(), String> {
                Ok(())
            }

            fn close(&self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let sessions = Sessions::default();
        let control = Arc::new(CountingClose(AtomicU64::new(0)));
        sessions
            .start("close-once", Kind::Terminal, || {
                Ok((control.clone() as Arc<dyn Control>, ()))
            })
            .unwrap();
        for _ in 0..5_000 {
            assert!(sessions.close("close-once"));
        }
        sessions.close_all();
        drop(sessions);
        assert_eq!(control.0.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn shutdown_closes_the_admitted_set_and_stops_new_process_admission() {
        let sessions = Sessions::default();
        let (running, control) = exec(&sessions, "before-shutdown");
        sessions.begin_shutdown();
        assert!(*control.closed.lock().unwrap());
        assert!(sessions.acquire_browser().is_err());

        let spawned = Arc::new(AtomicBool::new(false));
        let attempted = spawned.clone();
        let fake = Arc::new(Fake::default());
        assert_eq!(
            sessions
                .start("after-shutdown", Kind::Exec, || {
                    attempted.store(true, Ordering::SeqCst);
                    Ok((fake as Arc<dyn Control>, ()))
                })
                .err()
                .expect("new sessions are refused"),
            "guest is shutting down"
        );
        assert!(!spawned.load(Ordering::SeqCst));
        running.end(End::Exec(vec![]));
    }

    #[test]
    fn identifiers_and_persistent_classes_have_exact_fail_fast_limits() {
        let sessions = Sessions::default();
        for id in [
            "",
            ".",
            "-leading",
            "trailing-",
            "has space",
            "slash/name",
            "colon:name",
        ] {
            let fake = Arc::new(Fake::default());
            let error = sessions
                .start(id, Kind::Exec, || {
                    Ok((fake.clone() as Arc<dyn Control>, ()))
                })
                .err()
                .expect("malformed identifier is rejected");
            assert_eq!(error, "invalid session identifier");
        }
        let huge = "x".repeat(SESSION_ID_LIMIT + 1);
        let fake = Arc::new(Fake::default());
        assert_eq!(
            sessions
                .start(&huge, Kind::Exec, || {
                    Ok((fake.clone() as Arc<dyn Control>, ()))
                })
                .err()
                .expect("long identifier is rejected"),
            "invalid session identifier"
        );
        assert!(sessions.get(&huge).is_none());

        assert_eq!(
            sessions
                .start(
                    "panicking-spawn",
                    Kind::Exec,
                    || -> Result<(Arc<dyn Control>, ()), String> { panic!("injected spawn panic") },
                )
                .err()
                .expect("spawn panic is contained"),
            "session spawn failed"
        );

        let mut running = Vec::new();
        for index in 0..EXEC_SESSION_LIMIT {
            running.push(exec(&sessions, &format!("exec-{index}")).0);
        }
        let spawned = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let attempted = spawned.clone();
        let fake = Arc::new(Fake::default());
        assert_eq!(
            sessions
                .start("one-exec-too-many", Kind::Exec, || {
                    attempted.store(true, Ordering::SeqCst);
                    Ok((fake.clone() as Arc<dyn Control>, ()))
                })
                .err()
                .expect("exec quota is full"),
            "guest persistent session limit reached; retry later"
        );
        assert!(!spawned.load(Ordering::SeqCst), "failure precedes spawn");

        for index in 0..TERMINAL_SESSION_LIMIT {
            let fake = Arc::new(Fake::default());
            let (session, ()) = sessions
                .start(&format!("terminal-{index}"), Kind::Terminal, || {
                    Ok((fake.clone() as Arc<dyn Control>, ()))
                })
                .unwrap();
            running.push(session);
        }
        let fake = Arc::new(Fake::default());
        assert!(
            sessions
                .start("one-terminal-too-many", Kind::Terminal, || {
                    Ok((fake.clone() as Arc<dyn Control>, ()))
                })
                .is_err()
        );

        let browsers: Vec<_> = (0..BROWSER_SESSION_LIMIT)
            .map(|_| sessions.acquire_browser().unwrap())
            .collect();
        assert!(sessions.acquire_browser().is_err());
        drop(browsers);
        assert!(sessions.acquire_browser().is_ok());

        for session in running {
            session.end(End::Exec(vec![]));
        }
        let (recovered, _) = exec(&sessions, "recovered");
        recovered.end(End::Exec(vec![]));
    }

    #[test]
    fn simultaneous_duplicate_names_and_quota_edge_spawns_are_atomic() {
        use std::sync::Barrier;

        let sessions = Sessions::default();
        let barrier = Arc::new(Barrier::new(16));
        let spawned = Arc::new(AtomicU64::new(0));
        let threads: Vec<_> = (0..16)
            .map(|_| {
                let sessions = sessions.clone();
                let barrier = barrier.clone();
                let spawned = spawned.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    let fake = Arc::new(Fake::default());
                    sessions
                        .start("same-name", Kind::Exec, || {
                            spawned.fetch_add(1, Ordering::SeqCst);
                            Ok((fake as Arc<dyn Control>, ()))
                        })
                        .map(|(session, ())| session)
                })
            })
            .collect();
        let winners: Vec<_> = threads
            .into_iter()
            .filter_map(|thread| thread.join().unwrap().ok())
            .collect();
        assert_eq!(winners.len(), 1);
        assert_eq!(spawned.load(Ordering::SeqCst), 1);

        let barrier = Arc::new(Barrier::new(32));
        let spawned = Arc::new(AtomicU64::new(0));
        let threads: Vec<_> = (0..32)
            .map(|index| {
                let sessions = sessions.clone();
                let barrier = barrier.clone();
                let spawned = spawned.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    let fake = Arc::new(Fake::default());
                    sessions
                        .start(&format!("edge-{index}"), Kind::Exec, || {
                            spawned.fetch_add(1, Ordering::SeqCst);
                            Ok((fake as Arc<dyn Control>, ()))
                        })
                        .map(|(session, ())| session)
                })
            })
            .collect();
        let admitted: Vec<_> = threads
            .into_iter()
            .filter_map(|thread| thread.join().unwrap().ok())
            .collect();
        assert_eq!(admitted.len(), EXEC_SESSION_LIMIT - 1);
        assert_eq!(
            spawned.load(Ordering::SeqCst),
            (EXEC_SESSION_LIMIT - 1) as u64
        );
        for session in winners.into_iter().chain(admitted) {
            session.end(End::Exec(vec![]));
        }
        assert!(exec(&sessions, "quota-recovered").0.running());
    }

    #[tokio::test]
    async fn aggregate_output_is_reserved_once_and_released_on_every_cleanup_path() {
        let sessions = Sessions::with_test_limits(12, 12, 20);
        let (first, _) = exec(&sessions, "first");
        let (second, _) = exec(&sessions, "second");
        first.push(STDOUT, vec![b'a'; 12]).await;
        second.push(STDOUT, vec![b'b'; 8]).await;
        assert_eq!(sessions.inner.output.available_permits(), 0);

        // Ring replacement releases the old reservation before it reserves
        // the replacement. It never double-charges the same bytes.
        first.push(STDOUT, vec![b'c'; 12]).await;
        assert_eq!(sessions.inner.output.available_permits(), 0);
        assert_eq!(first.state.lock().unwrap().kept, 12);
        assert_eq!(second.state.lock().unwrap().kept, 8);

        assert!(sessions.close("first"));
        assert_eq!(sessions.inner.output.available_permits(), 12);

        let mut attachment = second.attach([0, 0]);
        second.end(End::Exec(vec![]));
        assert!(matches!(attachment.next().await, Some(Item::Output { .. })));
        assert!(matches!(attachment.next().await, Some(Item::End(_))));
        assert_eq!(sessions.inner.output.available_permits(), 20);
    }

    #[tokio::test]
    async fn ended_session_retention_is_bounded_and_eviction_releases_output() {
        let output = (ENDED_SESSION_LIMIT + 8) * 8;
        let sessions = Sessions::with_test_limits(8, 8, output);
        for index in 0..(ENDED_SESSION_LIMIT + 8) {
            let (session, _) = exec(&sessions, &format!("ended-{index}"));
            session.push(STDOUT, vec![b'x'; 8]).await;
            session.end(End::Exec(vec![]));
        }
        assert_eq!(sessions.len(), ENDED_SESSION_LIMIT);
        assert!(sessions.len() <= SESSION_ENTRY_LIMIT);
        assert_eq!(sessions.inner.output.available_permits(), 8 * 8);
    }

    async fn drain(att: &mut Attachment) -> (Vec<Item>, String) {
        let mut items = Vec::new();
        let mut text = String::new();
        while let Ok(Some(item)) = tokio::time::timeout(Duration::from_millis(50), att.next()).await
        {
            if let Item::Output { data, .. } = &item {
                text.push_str(std::str::from_utf8(data).unwrap());
            }
            let end = matches!(item, Item::End(_));
            items.push(item);
            if end {
                break;
            }
        }
        (items, text)
    }

    #[tokio::test]
    async fn attaching_again_goes_on_from_its_offsets() {
        let sessions = Sessions::default();
        let (s, _) = exec(&sessions, "run-1");
        let mut att = s.attach([0, 0]);
        s.push(STDOUT, b"one ".to_vec()).await;
        s.push(STDERR, b"err1 ".to_vec()).await;
        let first = att.next().await.unwrap();
        assert_eq!(
            first,
            Item::Output {
                stream: STDOUT,
                data: b"one ".to_vec()
            }
        );
        // The host got stdout only, then went; the command printed on.
        let got = [att.position()[STDOUT], 0];
        drop(att);
        s.push(STDOUT, b"two ".to_vec()).await;
        s.push(STDERR, b"err2".to_vec()).await;
        s.end(End::Exec(vec![ExecEvent::Exit {
            code: Some(0),
            signal: None,
        }]));
        let mut again = s.attach(got);
        assert_eq!(again.start(), [4, 0]);
        let (items, text) = drain(&mut again).await;
        assert_eq!(text, "err1 two err2", "in the order it was printed");
        assert!(matches!(items.last(), Some(Item::End(End::Exec(_)))));
        assert!(again.next().await.is_none(), "nothing after the end");

        // Never twice.
        assert!(
            sessions
                .start(
                    "run-1",
                    Kind::Exec,
                    || -> Result<(Arc<dyn Control>, ()), _> { panic!("started again") }
                )
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_new_attachment_takes_the_session_over() {
        let sessions = Sessions::default();
        let (s, _) = exec(&sessions, "x");
        let mut old = s.attach([0, 0]);
        let evicted = old.evicted();
        let new = s.attach([0, 0]);
        tokio::time::timeout(Duration::from_secs(1), evicted)
            .await
            .expect("the old one is told");
        assert!(old.next().await.is_none());
        drop(old);
        assert_eq!(
            s.state.lock().unwrap().attachment,
            2,
            "dropping the old one leaves the new"
        );
        drop(new);
        assert_eq!(s.state.lock().unwrap().attachment, 0);
    }

    #[tokio::test]
    async fn without_a_host_the_oldest_output_goes() {
        let sessions = Sessions::with_buffers(10, 10);
        let (s, _) = exec(&sessions, "loud");
        for chunk in ["aaaa", "bbbb", "cccc", "dddd"] {
            s.push(STDOUT, chunk.as_bytes().to_vec()).await;
        }
        s.push(STDERR, b"ee".to_vec()).await;
        let mut att = s.attach([0, 0]);
        assert_eq!(att.start(), [8, 0], "only what fits is kept");
        let (_, text) = drain(&mut att).await;
        assert_eq!(text, "ccccddddee");

        // A host that asked for an offset that's gone gets told what's lost.
        drop(att);
        let mut att = s.attach([2, 0]);
        assert_eq!(att.start(), [8, 0]);
        drop(att);
        // With a host attached, nothing goes: the command waits for it.
        att = s.attach([16, 2]);
        let pushing = tokio::spawn({
            let s = s.clone();
            async move {
                for chunk in ["ffff", "gggg", "hhhh", "iiii"] {
                    s.push(STDOUT, chunk.as_bytes().to_vec()).await;
                }
            }
        });
        let mut text = String::new();
        while text.len() < 16 {
            match tokio::time::timeout(Duration::from_secs(1), att.next()).await {
                Ok(Some(Item::Output { data, .. })) => {
                    text.push_str(std::str::from_utf8(&data).unwrap())
                }
                other => panic!("{other:?} after {text:?}"),
            }
        }
        assert_eq!(text, "ffffgggghhhhiiii");
        pushing.await.unwrap();
    }

    #[tokio::test]
    async fn an_attached_host_behind_holds_the_command_back() {
        let sessions = Sessions::with_buffers(8, 8);
        let (s, _) = exec(&sessions, "slow");
        let mut att = s.attach([0, 0]);
        s.push(STDOUT, b"12345678".to_vec()).await;
        let blocked =
            tokio::time::timeout(Duration::from_millis(100), s.push(STDOUT, b"9".to_vec())).await;
        assert!(blocked.is_err(), "waits for the host");
        let pushing = tokio::spawn({
            let s = s.clone();
            async move { s.push(STDOUT, b"9".to_vec()).await }
        });
        assert!(matches!(att.next().await, Some(Item::Output { .. })));
        // Asking for more says the first was sent.
        let next = tokio::time::timeout(Duration::from_secs(1), att.next())
            .await
            .unwrap();
        assert_eq!(
            next,
            Some(Item::Output {
                stream: STDOUT,
                data: b"9".to_vec()
            })
        );
        pushing.await.unwrap();

        // Once the host goes, it's dropped instead.
        drop(att);
        for _ in 0..4 {
            s.push(STDOUT, b"xxxx".to_vec()).await;
        }
        assert_eq!(s.printed()[STDOUT], 25);
    }

    #[tokio::test]
    async fn sessions_without_a_host_end_and_go() {
        let sessions = Sessions::default();
        let (running, fake) = exec(&sessions, "orphan");
        let (ended, _) = exec(&sessions, "done");
        ended.end(End::Exec(vec![]));
        let attached = running.attach([0, 0]);
        let now = Instant::now();
        sessions.sweep(now + KEEP_DETACHED * 2);
        assert!(!*fake.closed.lock().unwrap(), "a host has it");
        assert!(sessions.get("done").is_none(), "ended, and no host came");
        drop(attached);
        sessions.sweep(Instant::now() + KEEP_ENDED);
        assert!(sessions.get("orphan").is_some());
        assert!(!*fake.closed.lock().unwrap());
        sessions.sweep(Instant::now() + KEEP_DETACHED);
        assert!(*fake.closed.lock().unwrap(), "killed");
        running.end(End::Exec(vec![]));
        sessions.sweep(Instant::now() + KEEP_ENDED);
        assert!(sessions.is_empty());
    }

    #[tokio::test]
    async fn over_a_connection_that_breaks() {
        let sessions = Sessions::default();
        let (s, fake) = exec(&sessions, "conn");
        s.push(STDOUT, b"before\n".to_vec()).await;
        let (host, guest) = tokio::io::duplex(1 << 16);
        let (gr, gw) = tokio::io::split(guest);
        let serving = tokio::spawn(serve_exec_bounded(
            s.attach([0, 0]),
            gr,
            response_writer(gw, GuestRequestKind::AttachExec),
            false,
        ));
        let (mut hr, mut hw) = tokio::io::split(host);
        let ev: GuestEvent = read_frame(&mut hr).await.unwrap().unwrap();
        assert!(
            matches!(ev, GuestEvent::Attached { stdout: 0, .. }),
            "{ev:?}"
        );
        let ev: GuestEvent = read_frame(&mut hr).await.unwrap().unwrap();
        assert!(matches!(ev, GuestEvent::Exec(ExecEvent::Stdout { .. })));
        write_request(&mut hw, &GuestRequest::Signal { signal: 2 })
            .await
            .unwrap();
        while fake.signals.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        drop((hr, hw));
        serving.await.unwrap().unwrap();
        assert!(!*fake.closed.lock().unwrap(), "it runs on");
        s.push(STDOUT, b"after\n".to_vec()).await;
        s.end(End::Exec(vec![ExecEvent::Exit {
            code: Some(0),
            signal: None,
        }]));
        let (host, guest) = tokio::io::duplex(1 << 16);
        let (gr, gw) = tokio::io::split(guest);
        tokio::spawn(serve_exec_bounded(
            s.attach([7, 0]),
            gr,
            response_writer(gw, GuestRequestKind::AttachExec),
            false,
        ));
        let (mut hr, _hw) = tokio::io::split(host);
        let mut frames = Vec::new();
        while let Some(ev) = read_frame::<GuestEvent>(&mut hr).await.unwrap() {
            frames.push(ev);
        }
        assert!(
            matches!(&frames[..], [
            GuestEvent::Attached { stdout: 7, .. },
            GuestEvent::Exec(ExecEvent::Stdout { data }),
            GuestEvent::Exec(ExecEvent::Exit { code: Some(0), .. }),
        ] if data == "after\n"),
            "{frames:?}"
        );
    }

    #[tokio::test]
    async fn a_terminal_resumes_and_closes_only_when_asked() {
        let sessions = Sessions::default();
        let fake = Arc::new(Fake::default());
        let (s, ()) = sessions
            .start("t", Kind::Terminal, || {
                Ok((fake.clone() as Arc<dyn Control>, ()))
            })
            .unwrap();
        s.push(STDOUT, b"$ ".to_vec()).await;
        let (host, guest) = tokio::io::duplex(1 << 16);
        let (gr, gw) = tokio::io::split(guest);
        let serving = tokio::spawn(serve_terminal_bounded(
            s.attach([0, 0]),
            gr,
            response_writer(gw, GuestRequestKind::AttachTerminal),
            false,
        ));
        let (mut hr, mut hw) = tokio::io::split(host);
        let ev: GuestEvent = read_frame(&mut hr).await.unwrap().unwrap();
        assert!(matches!(ev, GuestEvent::Attached { stdout: 0, .. }));
        let mut prompt = [0u8; 2];
        hr.read_exact(&mut prompt).await.unwrap();
        hw.write_all(b"ls\x1b[8;1;2t\r").await.unwrap();
        while fake.typed.lock().unwrap().len() < 3 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(&fake.typed.lock().unwrap()[..], b"ls\r");
        drop((hr, hw));
        serving.await.unwrap().unwrap();
        assert!(!*fake.closed.lock().unwrap(), "a hang-up isn't a close");
        s.push(STDOUT, b"file\r\n".to_vec()).await;
        let (host, guest) = tokio::io::duplex(1 << 16);
        let (gr, gw) = tokio::io::split(guest);
        tokio::spawn(serve_terminal_bounded(
            s.attach([2, 0]),
            gr,
            response_writer(gw, GuestRequestKind::AttachTerminal),
            false,
        ));
        let (mut hr, _hw) = tokio::io::split(host);
        let ev: GuestEvent = read_frame(&mut hr).await.unwrap().unwrap();
        assert!(matches!(ev, GuestEvent::Attached { stdout: 2, .. }));
        let mut rest = [0u8; 6];
        hr.read_exact(&mut rest).await.unwrap();
        assert_eq!(&rest, b"file\r\n");
        assert!(sessions.close("t"));
        assert!(*fake.closed.lock().unwrap());
    }
}
