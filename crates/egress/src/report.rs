//! What the firewall refused, to the host agent, which passes it to `apid`
//! as the machine's events: a JSON line each on the host agent's socket.
//! Best effort, and once per machine, package, version and reason in 10
//! minutes: the log has every one.

use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub use anastro_agent_proto::firewall::PackageRefusal;
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;

const AGAIN: Duration = Duration::from_secs(600);
const QUEUED: usize = 1000;

static SENDER: OnceLock<mpsc::Sender<PackageRefusal>> = OnceLock::new();

type Key = (uuid::Uuid, String, String, Option<String>, String, String);

static SEEN: LazyLock<Mutex<lru::LruCache<Key, Instant>>> = LazyLock::new(|| {
    Mutex::new(lru::LruCache::new(
        NonZeroUsize::new(10_000).expect("nonzero"),
    ))
});

/// Whether `r` is new: not sent in the last 10 minutes.
fn fresh(r: &PackageRefusal) -> bool {
    let key = (
        r.machine,
        r.ecosystem.clone(),
        r.package.clone(),
        r.version.clone(),
        r.action.clone(),
        r.reason.clone(),
    );
    let mut seen = SEEN.lock().expect("seen");
    if seen.get(&key).is_some_and(|at| at.elapsed() < AGAIN) {
        return false;
    }
    seen.put(key, Instant::now());
    true
}

pub fn send(r: PackageRefusal) {
    if fresh(&r)
        && let Some(tx) = SENDER.get()
        && tx.try_send(r).is_err()
    {
        tracing::debug!("refusals queued for the host agent: full");
    }
}

/// Starts sending to the host agent's socket at `path`.
pub fn start(path: PathBuf) {
    let (tx, rx) = mpsc::channel(QUEUED);
    if SENDER.set(tx).is_ok() {
        tokio::spawn(run(path, rx));
    }
}

async fn run(path: PathBuf, mut rx: mpsc::Receiver<PackageRefusal>) {
    let mut conn: Option<tokio::net::UnixStream> = None;
    while let Some(r) = rx.recv().await {
        let Ok(mut line) = serde_json::to_vec(&r) else {
            continue;
        };
        line.push(b'\n');
        for attempt in 0..3 {
            if conn.is_none() {
                conn = tokio::net::UnixStream::connect(&path).await.ok();
            }
            if let Some(c) = conn.as_mut()
                && c.write_all(&line).await.is_ok()
            {
                break;
            }
            conn = None;
            if attempt == 2 {
                tracing::debug!(path = %path.display(), "the host agent's refusals socket: not sent");
            } else {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn lines_on_the_socket_once_in_a_while() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        start(path);
        let r = PackageRefusal {
            machine: uuid::Uuid::now_v7(),
            ecosystem: "npm".into(),
            package: "evil".into(),
            version: Some("1.0.0".into()),
            action: "refused".into(),
            reason: "malware".into(),
            ids: vec!["MAL-1".into()],
            at: time::OffsetDateTime::now_utc()
                .replace_nanosecond(0)
                .unwrap(),
        };
        send(r.clone());
        send(r.clone());
        let mut other = r.clone();
        other.version = Some("1.0.1".into());
        send(other.clone());
        let (s, _) = listener.accept().await.unwrap();
        use tokio::io::AsyncBufReadExt;
        let mut lines = tokio::io::BufReader::new(s).lines();
        let got: PackageRefusal =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(got, r);
        let got: PackageRefusal =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(got, other, "the same one again isn't sent");
    }
}
