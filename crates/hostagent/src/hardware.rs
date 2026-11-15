//! The node's hardware (§2.4): the capabilities it derives for placement,
//! a first benchmark before the host takes machines, and the report passed
//! on in heartbeats.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use anastro_agent_proto::BenchmarkAsk;
use anastro_api_types::hardware::BenchmarkState;
use anastro_hardware::{FileRequest, RoleDir};
use time::OffsetDateTime;

use crate::Args;

/// How long a first benchmark may hold registration.
const ENROLL_WAIT: Duration = Duration::from_secs(300);

pub struct Hardware {
    /// `cpu:*`, `mem:ecc` and `disk:*` of `vm_dir`'s disks.
    pub capabilities: Vec<String>,
    report: PathBuf,
    request: PathBuf,
    /// Without `machined`, the report collected here.
    own: Option<serde_json::Value>,
    /// What the session's heartbeats last carried.
    sent: Mutex<Option<serde_json::Value>>,
}

impl Hardware {
    pub async fn start(args: &Args) -> Self {
        let roles = [RoleDir::new("vm_disk", &args.vm_dir)];
        let own = if args.hardware_report.exists() {
            None
        } else {
            Some(anastro_hardware::local("", &roles).await)
        };
        // Its own look at vm_dir, which it has mounted by now: machined's
        // report may be from before.
        let facts = match &own {
            Some(r) => r.facts.clone(),
            None => {
                let dmi = if cfg!(target_os = "linux") {
                    anastro_hardware::facts::Dmi::read().await
                } else {
                    Default::default()
                };
                anastro_hardware::facts(&Default::default(), &dmi, &roles).await
            }
        };
        let capabilities = anastro_hardware::capabilities(&facts);
        tracing::info!(?capabilities, "derived from the hardware");
        Self {
            capabilities,
            report: args.hardware_report.clone(),
            request: args.hardware_request.clone(),
            own: own.and_then(|r| serde_json::to_value(r).ok()),
            sent: Mutex::new(None),
        }
    }

    /// With `machined`'s report stale (new hardware, or none yet), ask it for
    /// a benchmark and wait for it, a few minutes at most: it refuses at
    /// once while machines run here.
    pub async fn enroll(&self) {
        let Some(r) = anastro_hardware::read_report(&self.report) else {
            return;
        };
        if !r.benchmark_stale {
            return;
        }
        let at = OffsetDateTime::now_utc();
        if let Err(e) = anastro_hardware::write_request(
            &self.request,
            &FileRequest {
                requested_at: at,
                force: false,
            },
        ) {
            tracing::warn!(error = %e, "asking machined for a benchmark");
            return;
        }
        tracing::info!("waiting for the node's first benchmark");
        let deadline = tokio::time::Instant::now() + ENROLL_WAIT;
        while tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let Some(r) = anastro_hardware::read_report(&self.report) else {
                continue;
            };
            let s = &r.benchmark_status;
            if s.request.is_some_and(|t| t >= at) && s.state != BenchmarkState::Running {
                tracing::info!(state = ?s.state, message = ?s.message, "benchmark done");
                return;
            }
        }
        tracing::warn!("the benchmark is taking too long; registering without it");
    }

    /// A new session, or a heartbeat that didn't land: the next carries the
    /// report.
    pub fn reset(&self) {
        *self.sent.lock().unwrap() = None;
    }

    /// The report, if it changed since the session's last heartbeat.
    pub fn changed(&self) -> Option<serde_json::Value> {
        let now = std::fs::read(&self.report)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .or_else(|| self.own.clone())?;
        let mut sent = self.sent.lock().unwrap();
        (sent.as_ref() != Some(&now)).then(|| {
            *sent = Some(now.clone());
            now
        })
    }

    /// Pass a benchmark asked of the node on to `machined`.
    pub fn ask(&self, ask: Option<BenchmarkAsk>) {
        let Some(ask) = ask else { return };
        if self.own.is_some() {
            return;
        }
        let req = FileRequest {
            requested_at: ask.requested_at,
            force: ask.force,
        };
        if anastro_hardware::read_request(&self.request) == Some(req) {
            return;
        }
        if let Err(e) = anastro_hardware::write_request(&self.request, &req) {
            tracing::warn!(error = %e, "passing a benchmark request to machined");
        }
    }
}
