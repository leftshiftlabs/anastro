//! The local socket `machined` pauses and repoints a client through (§6.2).
//! One request a line, `pause`, `hold`, `repoint [<url>]` or `resume`, each
//! answered `ok` or `error: <why>`. `hold` and `repoint` pause writes first if
//! they aren't already. A pause lasts until `resume` or until the connection
//! closes, so a `machined` that dies mid-cutover leaves nothing waiting.

use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, Lines};
use tokio::net::UnixListener;
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

use crate::{Db, Pause};

/// Longest `machined` waits for an answer.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

/// Answer `machined` on `listener`. Only root may connect: whoever can pause
/// the client's writes can stall the API.
pub async fn serve(listener: UnixListener, db: Db) {
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(e) => {
                tracing::warn!(error = %e, "accepting a control connection");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        match stream.peer_cred() {
            Ok(cred) if cred.uid() == 0 => {}
            Ok(cred) => {
                tracing::warn!(uid = cred.uid(), "refused a control connection: not root");
                continue;
            }
            Err(e) => {
                tracing::warn!(error = %e, "refused a control connection");
                continue;
            }
        }
        let db = db.clone();
        tokio::spawn(async move {
            if let Err(e) = handle(stream, db).await {
                tracing::warn!(error = %e, "control connection");
            }
        });
    }
}

/// Answer one connection, already known to come from `machined`.
pub async fn handle<S>(stream: S, db: Db) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite,
{
    let (r, mut w) = tokio::io::split(stream);
    let mut lines = BufReader::new(r).lines();
    let mut pause: Option<(Pause, Instant)> = None;
    while let Some(line) = lines.next_line().await? {
        let line = line.trim();
        let (cmd, arg) = match line.split_once(' ') {
            Some((cmd, arg)) => (cmd, Some(arg.trim())),
            None => (line, None),
        };
        let reply = match apply(&db, &mut pause, cmd, arg).await {
            Ok(()) => "ok\n".to_owned(),
            Err(e) => {
                tracing::warn!(request = cmd, error = %e, "control request failed");
                format!("error: {e}\n")
            }
        };
        w.write_all(reply.as_bytes()).await?;
    }
    if let Some((_, since)) = pause {
        tracing::warn!(
            paused_ms = since.elapsed().as_millis() as u64,
            "control connection closed: writes resume"
        );
    }
    Ok(())
}

async fn apply(
    db: &Db,
    pause: &mut Option<(Pause, Instant)>,
    cmd: &str,
    arg: Option<&str>,
) -> Result<(), String> {
    match cmd {
        "pause" | "hold" | "repoint" => {
            if pause.is_none() {
                let p = db.pause().await.map_err(|e| e.to_string())?;
                tracing::warn!("writes paused");
                *pause = Some((p, Instant::now()));
            }
            let (p, _) = pause.as_mut().expect("paused");
            match cmd {
                "hold" => {
                    p.hold().await.map_err(|e| e.to_string())?;
                    tracing::warn!("reads held; pool connections closed");
                }
                "repoint" => {
                    p.repoint(arg).await.map_err(|e| e.to_string())?;
                    tracing::warn!(to = arg, "repointed; reads go on");
                }
                _ => {}
            }
            Ok(())
        }
        "resume" => {
            if let Some((_, since)) = pause.take() {
                tracing::warn!(
                    paused_ms = since.elapsed().as_millis() as u64,
                    "writes resumed"
                );
            }
            Ok(())
        }
        _ => Err(format!("unknown request {cmd:?}")),
    }
}

/// `machined`'s end. Dropping it resumes the client.
pub struct Client {
    lines: Lines<BufReader<OwnedReadHalf>>,
    w: OwnedWriteHalf,
}

impl Client {
    pub async fn connect(path: &Path) -> io::Result<Self> {
        Ok(Self::new(UnixStream::connect(path).await?))
    }

    pub fn new(stream: UnixStream) -> Self {
        let (r, w) = stream.into_split();
        Self {
            lines: BufReader::new(r).lines(),
            w,
        }
    }

    /// Writes wait from here, once those in flight have committed.
    pub async fn pause(&mut self) -> io::Result<()> {
        self.request("pause").await
    }

    /// Reads wait too, and the client closes its connections.
    pub async fn hold(&mut self) -> io::Result<()> {
        self.request("hold").await
    }

    /// Reconnect, to `url` or to the same DSN; reads go on.
    pub async fn repoint(&mut self, url: Option<&str>) -> io::Result<()> {
        match url {
            Some(url) => self.request(&format!("repoint {url}")).await,
            None => self.request("repoint").await,
        }
    }

    pub async fn resume(&mut self) -> io::Result<()> {
        self.request("resume").await
    }

    async fn request(&mut self, req: &str) -> io::Result<()> {
        let exchange = async {
            self.w.write_all(format!("{req}\n").as_bytes()).await?;
            let reply = self
                .lines
                .next_line()
                .await?
                .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?;
            match reply.strip_prefix("error: ") {
                Some(e) => Err(io::Error::other(e.to_owned())),
                None if reply == "ok" => Ok(()),
                None => Err(io::Error::other(format!("unexpected reply {reply:?}"))),
            }
        };
        tokio::time::timeout(REQUEST_TIMEOUT, exchange)
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, format!("{req}: no answer")))?
    }
}
