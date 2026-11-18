//! What the package firewall refused for this host's machines, from the
//! egress proxy (`anastrod egress`, a JSON line each on this socket), passed
//! to `apid`, which keeps each as the machine's event. Best effort: a few are
//! held while `apid` is unreachable; the proxy's log has every one.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anastro_agent_proto::firewall::PackageRefusal;
use anyhow::Context;
use tokio::io::AsyncBufReadExt;
use tokio::sync::mpsc;

use crate::secrets::ControlLink;

const QUEUED: usize = 1000;
const TRIES: u32 = 5;

/// Where `apid` gets them: a stand-in in tests.
pub trait Sink: Send + Sync + 'static {
    fn send<'a>(
        &'a self,
        r: &'a PackageRefusal,
    ) -> futures::future::BoxFuture<'a, anyhow::Result<()>>;
}

impl Sink for ControlLink {
    fn send<'a>(
        &'a self,
        r: &'a PackageRefusal,
    ) -> futures::future::BoxFuture<'a, anyhow::Result<()>> {
        Box::pin(async move {
            self.call::<_, serde_json::Value>(
                &format!("/v1/agent/machines/{}/package-refusals", r.machine),
                r,
            )
            .await
            .map(|_| ())
        })
    }
}

/// Listens on `path` (root's alone) and passes what comes to `sink`.
pub fn serve(path: &Path, sink: Arc<dyn Sink>) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::remove_file(path);
    let listener = tokio::net::UnixListener::bind(path)
        .with_context(|| format!("binding {}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    let (tx, rx) = mpsc::channel(QUEUED);
    tokio::spawn(forward(rx, sink));
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            };
            let tx = tx.clone();
            tokio::spawn(async move {
                let mut lines = tokio::io::BufReader::new(stream).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    match serde_json::from_str::<PackageRefusal>(&line) {
                        Ok(r) => {
                            if tx.try_send(r).is_err() {
                                tracing::debug!("package refusals for apid: queue full");
                            }
                        }
                        Err(e) => {
                            tracing::debug!(error = %e, "a package refusal that doesn't parse")
                        }
                    }
                }
            });
        }
    });
    Ok(())
}

async fn forward(mut rx: mpsc::Receiver<PackageRefusal>, sink: Arc<dyn Sink>) {
    while let Some(r) = rx.recv().await {
        for n in 1..=TRIES {
            match sink.send(&r).await {
                Ok(()) => break,
                Err(e) if n == TRIES => {
                    tracing::warn!(machine = %r.machine, package = r.package, error = format!("{e:#}"), "a package refusal apid didn't take");
                }
                Err(_) => tokio::time::sleep(Duration::from_secs(5 * u64::from(n))).await,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use tokio::io::AsyncWriteExt;

    use super::*;

    #[derive(Default)]
    struct Fake {
        got: Mutex<Vec<PackageRefusal>>,
        fail_first: Mutex<bool>,
    }

    impl Sink for Fake {
        fn send<'a>(
            &'a self,
            r: &'a PackageRefusal,
        ) -> futures::future::BoxFuture<'a, anyhow::Result<()>> {
            Box::pin(async move {
                if std::mem::take(&mut *self.fail_first.lock().unwrap()) {
                    anyhow::bail!("unreachable");
                }
                self.got.lock().unwrap().push(r.clone());
                Ok(())
            })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn lines_from_the_proxy_reach_apid() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let path = dir.path().join("r.sock");
        let fake = Arc::new(Fake::default());
        *fake.fail_first.lock().unwrap() = true;
        serve(&path, fake.clone()).unwrap();
        let r = PackageRefusal {
            machine: uuid::Uuid::now_v7(),
            ecosystem: "npm".into(),
            package: "evil".into(),
            version: Some("1.0.0".into()),
            action: "refused".into(),
            reason: "malware".into(),
            ids: vec!["MAL-1".into()],
            at: time::OffsetDateTime::UNIX_EPOCH,
        };
        let mut s = tokio::net::UnixStream::connect(&path).await.unwrap();
        s.write_all(b"not json\n").await.unwrap();
        s.write_all(format!("{}\n", serde_json::to_string(&r).unwrap()).as_bytes())
            .await
            .unwrap();
        for _ in 0..100 {
            if !fake.got.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        assert_eq!(*fake.got.lock().unwrap(), [r], "retried once apid failed");
    }
}
