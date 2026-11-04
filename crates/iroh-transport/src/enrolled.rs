//! The endpoints allowed to reach this node over iroh (§11.4).
//!
//! `apid` follows the set in Postgres and hands it to the relay as a file with
//! one endpoint ID per line (`#` starts a comment), replaced atomically. A
//! missing file means nobody is enrolled; an unreadable or malformed one keeps
//! the last good set.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use iroh::EndpointId;
use tokio::sync::watch;

const POLL: Duration = Duration::from_secs(1);

pub type EndpointSet = Arc<HashSet<EndpointId>>;

#[derive(Debug, Clone)]
pub struct Enrolled(watch::Receiver<EndpointSet>);

impl Enrolled {
    pub fn fixed(ids: impl IntoIterator<Item = EndpointId>) -> Self {
        let (_tx, rx) = watch::channel(Arc::new(ids.into_iter().collect()));
        Self(rx)
    }

    /// Follow a set maintained elsewhere (by `apid`, from Postgres).
    pub fn from_receiver(rx: watch::Receiver<EndpointSet>) -> Self {
        Self(rx)
    }

    /// Load `path` and keep following it.
    pub fn watch_file(path: PathBuf) -> Self {
        let mut stamp = stamp_of(&path);
        let initial = load(&path).unwrap_or_else(|e| {
            tracing::error!(path = %path.display(), error = %e, "enrolled endpoints unreadable; denying everyone");
            HashSet::new()
        });
        tracing::info!(path = %path.display(), count = initial.len(), "enrolled endpoints");
        let (tx, rx) = watch::channel(Arc::new(initial));
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(POLL).await;
                if tx.is_closed() {
                    return;
                }
                let now = stamp_of(&path);
                if now == stamp {
                    continue;
                }
                stamp = now;
                match load(&path) {
                    Ok(set) => {
                        tracing::info!(count = set.len(), "enrolled endpoints changed");
                        tx.send_replace(Arc::new(set));
                    }
                    Err(e) => {
                        tracing::error!(path = %path.display(), error = %e, "enrolled endpoints unreadable; keeping the previous set");
                    }
                }
            }
        });
        Self(rx)
    }

    /// Everyone in either set, following both.
    pub fn union(self, other: Enrolled) -> Self {
        let (mut a, mut b) = (self.0, other.0);
        let merged = |a: &watch::Receiver<EndpointSet>, b: &watch::Receiver<EndpointSet>| {
            Arc::new(
                a.borrow()
                    .union(&b.borrow())
                    .copied()
                    .collect::<HashSet<_>>(),
            )
        };
        let (tx, rx) = watch::channel(merged(&a, &b));
        tokio::spawn(async move {
            let (mut a_open, mut b_open) = (true, true);
            while a_open || b_open {
                tokio::select! {
                    r = a.changed(), if a_open => a_open = r.is_ok(),
                    r = b.changed(), if b_open => b_open = r.is_ok(),
                    () = tx.closed() => return,
                }
                tx.send_replace(merged(&a, &b));
            }
        });
        Self(rx)
    }

    pub fn contains(&self, id: &EndpointId) -> bool {
        self.0.borrow().contains(id)
    }

    /// The current set, and a receiver that wakes on every change.
    pub fn subscribe(&self) -> watch::Receiver<EndpointSet> {
        self.0.clone()
    }
}

/// Detects replacement as well as edits: enrollment writes a new file and renames
/// it into place, so the inode changes even when size and mtime collide (every
/// entry is the same length).
type Stamp = Option<(SystemTime, u64, u64)>;

fn stamp_of(path: &Path) -> Stamp {
    let m = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    let ino = std::os::unix::fs::MetadataExt::ino(&m);
    #[cfg(not(unix))]
    let ino = 0;
    Some((m.modified().ok()?, m.len(), ino))
}

fn load(path: &Path) -> anyhow::Result<HashSet<EndpointId>> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(HashSet::new()),
        Err(e) => return Err(e.into()),
    };
    parse(&text)
}

/// The file form of a set, sorted so rewrites of an unchanged set are identical.
pub fn render(ids: &HashSet<EndpointId>) -> String {
    let mut lines: Vec<String> = ids.iter().map(|id| format!("{id}\n")).collect();
    lines.sort();
    format!(
        "# Written by apid from auth.nodes and auth.devices (§11.4). Do not edit.\n{}",
        lines.concat()
    )
}

pub fn parse(text: &str) -> anyhow::Result<HashSet<EndpointId>> {
    let mut set = HashSet::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or("").trim();
        let Some(id) = line.split_whitespace().next() else {
            continue;
        };
        let id = id
            .parse()
            .map_err(|e| anyhow::anyhow!("line {}: {id:?} is not an endpoint ID: {e}", i + 1))?;
        set.insert(id);
    }
    Ok(set)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ids_comments_and_labels() {
        let a = iroh::SecretKey::generate().public();
        let b = iroh::SecretKey::generate().public();
        let set = parse(&format!("# nodes\n{a} cp1\n\n  {b}   # laptop\n")).unwrap();
        assert_eq!(set, HashSet::from([a, b]));
        assert!(parse("not-a-key\n").is_err());
        assert_eq!(parse(&render(&set)).unwrap(), set);
    }

    #[tokio::test]
    async fn union_follows_both() {
        let a = iroh::SecretKey::generate().public();
        let b = iroh::SecretKey::generate().public();
        let (tx, rx) = watch::channel(Arc::new(HashSet::from([a])));
        let both = Enrolled::from_receiver(rx).union(Enrolled::fixed([b]));
        assert!(both.contains(&a) && both.contains(&b));
        let mut changes = both.subscribe();
        tx.send_replace(Arc::new(HashSet::new()));
        changes.changed().await.unwrap();
        assert!(!both.contains(&a) && both.contains(&b));
    }
}
