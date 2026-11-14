//! Sessions (§9.6): the guest agent keeps each command and terminal by ID,
//! apart from the host agent's connection to it, with what it printed. A
//! connection that ends (a live move resets them all) leaves it running; the
//! host agent on the machine's new host attaches by ID with the offsets it
//! got to, and the output goes on from there: nothing is lost, sent twice or
//! run again.
//!
//! Each stream's offset counts the bytes it printed. Buffers are bounded: an
//! exec keeps its last [`EXEC_BUFFER`] bytes of output, a terminal its last
//! [`TERMINAL_BUFFER`]. While a host is attached and that far behind, the
//! command waits to write, as on a pipe; while none is, the oldest output
//! goes, and a host attaching later is told where what's kept starts.
//! A session without a host is kept for [`KEEP_DETACHED`]: a command or shell
//! still running then is killed. One that ended is dropped [`KEEP_ENDED`]
//! after it ended or its host went, whichever is later.
//!
//! Portable, so the host agent's and `apid`'s tests run the same sessions
//! behind their stand-in guests.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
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

use crate::term::{Input, InputFilter};

pub const EXEC_BUFFER: usize = 4 << 20;
pub const TERMINAL_BUFFER: usize = 1 << 20;
pub const KEEP_DETACHED: Duration = Duration::from_secs(600);
pub const KEEP_ENDED: Duration = Duration::from_secs(60);

pub const STDOUT: usize = 0;
pub const STDERR: usize = 1;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What runs in a session, as its driver started it.
pub trait Control: Send + Sync {
    /// To its process group.
    fn signal(&self, signal: i32) -> Result<(), String>;
    /// End it: an exec's process group is killed, a terminal hung up.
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
    map: Arc<Mutex<HashMap<String, Arc<Session>>>>,
    ids: Arc<AtomicU64>,
    /// Output kept for an exec and for a terminal.
    buffers: (usize, usize),
}

impl Default for Sessions {
    fn default() -> Self {
        Self::with_buffers(EXEC_BUFFER, TERMINAL_BUFFER)
    }
}

impl Sessions {
    pub fn with_buffers(exec: usize, terminal: usize) -> Self {
        Self {
            map: Arc::default(),
            ids: Arc::default(),
            buffers: (exec, terminal),
        }
    }

    /// An ID for a request that brought none.
    pub fn new_id(&self) -> String {
        format!("guest-{}", self.ids.fetch_add(1, Ordering::Relaxed))
    }

    /// Start session `id` with what `spawn` starts, unless there's one by
    /// that ID already.
    pub fn start<T>(
        &self,
        id: &str,
        kind: Kind,
        spawn: impl FnOnce() -> Result<(Arc<dyn Control>, T), String>,
    ) -> Result<(Arc<Session>, T), String> {
        let mut map = self.map.lock().expect("sessions");
        if map.contains_key(id) {
            return Err(format!("session {id} exists, and isn't started again"));
        }
        let (control, t) = spawn()?;
        let cap = match kind {
            Kind::Exec => self.buffers.0,
            Kind::Terminal => self.buffers.1,
        };
        let session = Arc::new(Session::new(id.to_owned(), kind, control, cap));
        map.insert(id.to_owned(), session.clone());
        Ok((session, t))
    }

    pub fn get(&self, id: &str) -> Option<Arc<Session>> {
        self.map.lock().expect("sessions").get(id).cloned()
    }

    pub fn len(&self) -> usize {
        self.map.lock().expect("sessions").len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// To every running exec's process group.
    pub fn signal_execs(&self, signal: i32) -> Result<(), String> {
        let execs: Vec<_> = self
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
        s.control.close();
        true
    }

    /// Drop the ended sessions no host came back for, and end the running
    /// ones none came back for in time.
    pub fn sweep(&self, now: Instant) {
        let mut close = Vec::new();
        self.map.lock().expect("sessions").retain(|_, s| {
            let mut st = s.state.lock().expect("session");
            let Some(detached) = st.detached_at.filter(|_| st.attachment == 0) else {
                return true;
            };
            match st.ended_at {
                Some(ended) => now.saturating_duration_since(detached.max(ended)) < KEEP_ENDED,
                None => {
                    if now.saturating_duration_since(detached) >= KEEP_DETACHED && !st.closing {
                        st.closing = true;
                        close.push(s.clone());
                    }
                    true
                }
            }
        });
        for s in close {
            s.control.close();
        }
    }
}

pub struct Session {
    pub id: String,
    pub kind: Kind,
    control: Arc<dyn Control>,
    cap: usize,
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
}

impl State {
    fn append(&mut self, stream: usize, data: Vec<u8>, cap: usize) {
        let len = data.len();
        self.log.push_back(Chunk {
            stream,
            at: self.end[stream],
            data,
        });
        self.end[stream] += len as u64;
        self.kept += len;
        while self.kept > cap && self.log.len() > 1 {
            let c = self.log.pop_front().expect("longer than one");
            self.first += 1;
            self.kept -= c.data.len();
            self.kept_from[c.stream] = c.at + c.data.len() as u64;
        }
    }

    fn unsent(&self) -> u64 {
        (0..2)
            .map(|i| self.end[i].saturating_sub(self.sent[i]))
            .sum()
    }
}

impl Session {
    fn new(id: String, kind: Kind, control: Arc<dyn Control>, cap: usize) -> Self {
        Self {
            id,
            kind,
            control,
            cap,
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
        let mut data = Some(data);
        loop {
            let mut rx = self.changed.subscribe();
            {
                let mut s = self.state.lock().expect("session");
                let len = data.as_ref().expect("not yet pushed").len() as u64;
                let unsent = s.unsent();
                if s.attachment == 0 || unsent == 0 || unsent + len <= self.cap as u64 {
                    s.append(stream, data.take().expect("not yet pushed"), self.cap);
                    break;
                }
            }
            let _ = rx.changed().await;
        }
        self.bump();
    }

    pub fn end(&self, end: End) {
        {
            let mut s = self.state.lock().expect("session");
            s.ended = Some(end);
            s.ended_at = Some(Instant::now());
        }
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
pub async fn serve_exec<R, W>(
    mut att: Attachment,
    mut r: R,
    mut w: W,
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
        write_frame(&mut w, &attached).await?;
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
                        Err(message) => (vec![ExecEvent::Error { message }], false),
                    },
                    Ok(Some(_)) => continue,
                    // The host went. A live move resets every connection;
                    // its next host attaches again.
                    Ok(None) | Err(_) => {
                        if legacy {
                            session.control.close();
                        }
                        return Ok(());
                    }
                },
            };
            for ev in events {
                let frame = GuestEvent::Exec(ev);
                tokio::select! {
                    written = write_frame(&mut w, &frame) => written?,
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
pub async fn serve_terminal<R, W>(
    mut att: Attachment,
    mut r: R,
    mut w: W,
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
        write_frame(&mut w, &attached).await?;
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
                    w.write_all(&data).await?;
                    w.flush().await?;
                }
                Some(Item::Lost(_)) => {}
                Some(Item::End(_)) | None => return io::Result::Ok(()),
            }
        }
    };
    tokio::select! {
        () = input => {
            if legacy {
                session.control.close();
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
        let serving = tokio::spawn(serve_exec(s.attach([0, 0]), gr, gw, false));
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
        tokio::spawn(serve_exec(s.attach([7, 0]), gr, gw, false));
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
        let serving = tokio::spawn(serve_terminal(s.attach([0, 0]), gr, gw, false));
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
        tokio::spawn(serve_terminal(s.attach([2, 0]), gr, gw, false));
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
