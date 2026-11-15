//! The machine's browser (§15.3): one headless Chromium, started by the first
//! connection that asks for it and kept while the machine runs. Each
//! connection is a TCP stream to its DevTools port, on the guest's loopback
//! only, so the agent's tools and the web UI's view are clients of the same
//! browser.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::net::TcpStream;
use tokio::process::Child;
use tokio::sync::Mutex;

use anastro_agent_proto::guest::BROWSER_PATH_MAX;

use crate::containment::{Containment, Containments};

/// The binaries tried, in this order, on the `PATH` it's given.
const NAMES: &[&str] = &[
    "chrome-headless-shell",
    "chromium",
    "chromium-browser",
    "google-chrome",
    "google-chrome-stable",
];

/// How long Chromium has to open its DevTools port: seconds as a rule, but
/// a busy machine with two CPUs can take a minute.
const START: Duration = Duration::from_secs(90);

pub struct Browser {
    /// Its profile: cookies and storage stay across restarts of the browser.
    profile: PathBuf,
    /// The environment it runs with; its `PATH` is where it's looked for.
    env: Vec<(String, String)>,
    containment: Containments,
    shutting_down: AtomicBool,
    running: Mutex<Option<Running>>,
}

struct Running {
    child: Child,
    port: u16,
    path: String,
    containment: Containment,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.containment.kill();
        let _ = self.child.start_kill();
    }
}

impl Running {
    async fn stop(mut self) {
        self.containment.kill();
        let _ = self.child.start_kill();
        let _ = self.child.wait().await;
        self.containment.kill_and_wait().await;
    }
}

impl Browser {
    pub fn new(
        profile: impl Into<PathBuf>,
        env: Vec<(String, String)>,
        containment: Containments,
    ) -> Self {
        Self {
            profile: profile.into(),
            env,
            containment,
            shutting_down: AtomicBool::new(false),
            running: Mutex::new(None),
        }
    }

    /// A stream to the browser's DevTools port, and its WebSocket's path;
    /// starting it first if it isn't running.
    pub async fn connect(&self) -> Result<(TcpStream, String), String> {
        if self.shutting_down.load(Ordering::Acquire) {
            return Err("the browser is shutting down".into());
        }
        let mut running = self.running.lock().await;
        if self.shutting_down.load(Ordering::Acquire) {
            return Err("the browser is shutting down".into());
        }
        if let Some(r) = running.as_mut()
            && matches!(r.child.try_wait(), Ok(None))
            && let Ok(stream) = TcpStream::connect(("127.0.0.1", r.port)).await
        {
            return Ok((stream, r.path.clone()));
        }
        if let Some(stale) = running.take() {
            stale.stop().await;
        }
        let r = self.start().await?;
        let stream = TcpStream::connect(("127.0.0.1", r.port))
            .await
            .map_err(|e| format!("connecting to the browser: {e}"))?;
        let path = r.path.clone();
        *running = Some(r);
        Ok((stream, path))
    }

    /// Stop Chromium and wait until its cgroup has no descendants.
    pub async fn shutdown(&self) {
        self.shutting_down.store(true, Ordering::Release);
        if let Some(running) = self.running.lock().await.take() {
            running.stop().await;
        }
    }

    async fn start(&self) -> Result<Running, String> {
        // Authorize process creation before probing binaries or touching the
        // profile. Production macOS rejects here because it cannot contain a
        // complete descendant tree.
        let containment = self.containment.browser()?;
        let path_var = self
            .env
            .iter()
            .find(|(k, _)| k == "PATH")
            .map(|(_, v)| v.as_str())
            .unwrap_or("/usr/bin:/bin");
        let binary = find(path_var)
            .ok_or("this machine's image has no browser (chromium isn't on its PATH)")?;
        std::fs::create_dir_all(&self.profile)
            .map_err(|e| format!("making {}: {e}", self.profile.display()))?;
        // A browser that died (or a machine restored from a snapshot) leaves
        // its port file and its profile's lock behind.
        let port_file = self.profile.join("DevToolsActivePort");
        for stale in [
            "DevToolsActivePort",
            "SingletonLock",
            "SingletonSocket",
            "SingletonCookie",
        ] {
            let _ = std::fs::remove_file(self.profile.join(stale));
        }
        let mut child = containment
            .command(&binary, &self.env)
            .args(args(&self.profile))
            .current_dir(&self.profile)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("starting {}: {e}", binary.display()))?;
        let deadline = tokio::time::Instant::now() + START;
        loop {
            if let Some((port, path)) = read_port_file(&port_file) {
                return Ok(Running {
                    child,
                    port,
                    path,
                    containment,
                });
            }
            if let Ok(Some(status)) = child.try_wait() {
                containment.kill_and_wait().await;
                return Err(format!("the browser exited as it started ({status})"));
            }
            if tokio::time::Instant::now() > deadline {
                containment.kill();
                let _ = child.start_kill();
                let _ = child.wait().await;
                containment.kill_and_wait().await;
                return Err(format!(
                    "the browser didn't open its DevTools port in {}s",
                    START.as_secs()
                ));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

fn read_port_file(path: &Path) -> Option<(u16, String)> {
    let file = rustix::fs::open(
        path,
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::CLOEXEC | rustix::fs::OFlags::NOFOLLOW,
        rustix::fs::Mode::empty(),
    )
    .ok()?;
    let file = std::fs::File::from(file);
    let mut bytes = Vec::with_capacity(BROWSER_PATH_MAX + 1);
    file.take((BROWSER_PATH_MAX + 1) as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > BROWSER_PATH_MAX {
        return None;
    }
    parse_port_file(std::str::from_utf8(&bytes).ok()?)
}

/// Headless, as root in a VM (which is the sandbox), on the guest's loopback.
fn args(profile: &Path) -> Vec<String> {
    [
        "--headless=new",
        "--no-sandbox",
        "--disable-gpu",
        "--disable-dev-shm-usage",
        "--remote-debugging-address=127.0.0.1",
        "--remote-debugging-port=0",
        "--no-first-run",
        "--no-default-browser-check",
        "--disable-sync",
        "--password-store=basic",
        "--mute-audio",
        "--hide-crash-restore-bubble",
        // A page nobody looks at in a headless window still runs and paints,
        // for the screencast.
        "--disable-background-timer-throttling",
        "--disable-backgrounding-occluded-windows",
        "--disable-renderer-backgrounding",
        "--disable-features=Translate,MediaRouter,OptimizationHints",
        "--window-size=1280,800",
    ]
    .into_iter()
    .map(String::from)
    .chain([format!("--user-data-dir={}", profile.display())])
    .chain(["about:blank".to_owned()])
    .collect()
}

fn find(path: &str) -> Option<PathBuf> {
    NAMES.iter().find_map(|name| {
        path.split(':')
            .map(|dir| Path::new(dir).join(name))
            .find(|p| p.is_file())
    })
}

/// Chromium's `DevToolsActivePort`: the port, then the browser's path.
fn parse_port_file(s: &str) -> Option<(u16, String)> {
    let mut lines = s.lines();
    let port = lines.next()?.trim().parse().ok()?;
    let path = lines.next()?.trim();
    (path.len() <= BROWSER_PATH_MAX && path.starts_with("/devtools/browser/"))
        .then(|| (port, path.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn production_macos_denies_before_touching_the_browser_profile() {
        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path().join("profile");
        let containment =
            Containments::new(false, crate::containment::BROWSER_PROCESS_LIMIT).unwrap();
        let browser = Browser::new(
            &profile,
            vec![("PATH".to_owned(), "/usr/bin:/bin".to_owned())],
            containment,
        );

        let Err(error) = browser.connect().await else {
            panic!("production macOS unexpectedly authorized a browser");
        };
        assert!(error.contains("descendant process containment"), "{error}");
        assert!(!profile.exists());
    }

    #[test]
    fn port_file() {
        assert_eq!(
            parse_port_file("41233\n/devtools/browser/0b1c\n"),
            Some((41233, "/devtools/browser/0b1c".into()))
        );
        let oversized = format!(
            "41233\n/devtools/browser/{}\n",
            "x".repeat(BROWSER_PATH_MAX)
        );
        assert_eq!(parse_port_file(&oversized), None);
        // Written but not yet whole.
        assert_eq!(parse_port_file("41233\n"), None);
        assert_eq!(parse_port_file(""), None);
        assert_eq!(parse_port_file("x\n/devtools/browser/0b1c"), None);
    }

    #[test]
    fn profile_last_but_the_page() {
        let a = args(Path::new("/root/.cache/anastro/browser"));
        assert_eq!(a.last().unwrap(), "about:blank");
        assert!(a.contains(&"--user-data-dir=/root/.cache/anastro/browser".to_owned()));
    }
}
