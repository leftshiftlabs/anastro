//! Push notifications on people's phones through APNs (§15.7), with the
//! operator's own key (`[push.apns]`), for the iOS app signed with their team
//! and bundle ID.
//!
//! A trigger on `pi.threads` queues a thread's changes worth telling in
//! `threads.push_outbox`: it waits, failed or finished, or stopped waiting.
//! Each `apid` with the key drains it, sending each of the thread's people's
//! phones (its creator and who it acts as) the notice the web UI would show,
//! and the count of threads waiting on someone as the app's badge; a change
//! that's no longer true by then only updates the badge. A token APNs says
//! is gone is dropped. A send that fails everywhere is tried again for up to
//! an hour; one that reached a phone isn't, so none is told twice.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use anastro_db::push::{self as outbox, Recipient};
use anastro_db::threads::{self, Thread};
use data_encoding::BASE64URL_NOPAD;
use p256::ecdsa::signature::Signer as _;
use p256::pkcs8::DecodePrivateKey as _;
use serde_json::json;
use uuid::Uuid;

use crate::AppState;

pub const PRODUCTION: &str = "https://api.push.apple.com";
pub const SANDBOX: &str = "https://api.sandbox.push.apple.com";

/// APNs takes a provider token for an hour, and refuses one refreshed more
/// often than every twenty minutes.
const TOKEN_LIFE: Duration = Duration::from_secs(40 * 60);
/// Without a doorbell (or one missed), how often the outbox is looked at.
const POLL: Duration = Duration::from_secs(15);
/// What an `apid` without the key leaves for one with it.
const UNSENT_KEPT: Duration = Duration::from_secs(10 * 60);

/// The operator's APNs key, and a client for APNs.
pub struct Apns {
    team_id: String,
    key_id: String,
    topic: String,
    key: p256::ecdsa::SigningKey,
    http: reqwest::Client,
    production: String,
    sandbox: String,
    token: Mutex<Option<(String, Instant)>>,
}

/// What APNs made of a notification.
#[derive(Debug, PartialEq, Eq)]
pub enum Sent {
    Delivered,
    /// The token is no good for this app here: unregistered (410), or not
    /// a token of this environment or topic.
    BadToken(String),
    /// Try again later, or fix the key: `reason (status)`.
    Failed(String),
}

/// A notification: a notice with the thread it's about, or only the badge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    pub alert: Option<Alert>,
    pub badge: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alert {
    pub title: String,
    pub body: String,
    /// Groups a thread's notices, and a newer one replaces the older.
    pub thread: Option<Uuid>,
    /// Where tapping it goes: `anastro://projects/<p>/threads/<t>`.
    pub link: Option<String>,
}

impl Notification {
    fn payload(&self) -> serde_json::Value {
        let Some(alert) = &self.alert else {
            return json!({ "aps": { "badge": self.badge } });
        };
        let mut aps = json!({
            "alert": { "title": alert.title, "body": alert.body },
            "badge": self.badge,
            "sound": "default",
        });
        if let Some(t) = alert.thread {
            aps["thread-id"] = t.to_string().into();
        }
        let mut payload = json!({ "aps": aps });
        if let Some(link) = &alert.link {
            payload["link"] = link.clone().into();
        }
        payload
    }
}

impl Apns {
    /// `key` is the `.p8` file Apple gave: a PKCS#8 P-256 key, PEM.
    pub fn new(team_id: &str, key_id: &str, topic: &str, key: &str) -> anyhow::Result<Self> {
        let key = p256::ecdsa::SigningKey::from_pkcs8_pem(key.trim())
            .map_err(|e| anyhow::anyhow!("the APNs key isn't a .p8 key from Apple: {e}"))?;
        Ok(Self {
            team_id: team_id.to_owned(),
            key_id: key_id.to_owned(),
            topic: topic.to_owned(),
            key,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()?,
            production: PRODUCTION.to_owned(),
            sandbox: SANDBOX.to_owned(),
            token: Mutex::new(None),
        })
    }

    /// Somewhere else to send them: a fake APNs, in tests.
    pub fn with_urls(mut self, production: &str, sandbox: &str) -> Self {
        self.production = production.trim_end_matches('/').to_owned();
        self.sandbox = sandbox.trim_end_matches('/').to_owned();
        self
    }

    /// The provider token: an ES256 JWT by the key, its team as the issuer.
    fn provider_token(&self) -> String {
        let mut cached = self.token.lock().unwrap();
        if let Some((token, made)) = cached.as_ref()
            && made.elapsed() < TOKEN_LIFE
        {
            return token.clone();
        }
        let iat = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let header = json!({ "alg": "ES256", "kid": self.key_id });
        let claims = json!({ "iss": self.team_id, "iat": iat });
        let signing_input = format!(
            "{}.{}",
            BASE64URL_NOPAD.encode(header.to_string().as_bytes()),
            BASE64URL_NOPAD.encode(claims.to_string().as_bytes())
        );
        let signature: p256::ecdsa::Signature = self.key.sign(signing_input.as_bytes());
        let token = format!(
            "{signing_input}.{}",
            BASE64URL_NOPAD.encode(&signature.to_bytes())
        );
        *cached = Some((token.clone(), Instant::now()));
        token
    }

    pub async fn send(&self, token: &str, sandbox: bool, note: &Notification) -> Sent {
        let base = if sandbox {
            &self.sandbox
        } else {
            &self.production
        };
        let mut req = self
            .http
            .post(format!("{base}/3/device/{token}"))
            .bearer_auth(self.provider_token())
            .header("apns-topic", &self.topic)
            .header("apns-push-type", "alert")
            .json(&note.payload());
        req = match &note.alert {
            Some(alert) => {
                let expires = SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs()
                    + 3600;
                req = req
                    .header("apns-priority", "10")
                    .header("apns-expiration", expires.to_string());
                match alert.thread {
                    Some(t) => req.header("apns-collapse-id", t.to_string()),
                    None => req,
                }
            }
            None => req.header("apns-priority", "5"),
        };
        let resp = match req.send().await {
            Ok(r) => r,
            Err(e) => return Sent::Failed(format!("reaching APNs: {e}")),
        };
        let status = resp.status();
        if status.is_success() {
            return Sent::Delivered;
        }
        let reason = resp
            .json::<serde_json::Value>()
            .await
            .ok()
            .and_then(|v| v["reason"].as_str().map(str::to_owned))
            .unwrap_or_default();
        if reason == "ExpiredProviderToken" {
            self.token.lock().unwrap().take();
        }
        let why = format!("{reason} ({})", status.as_u16());
        if status.as_u16() == 410
            || matches!(
                reason.as_str(),
                "BadDeviceToken" | "DeviceTokenNotForTopic" | "Unregistered"
            )
        {
            Sent::BadToken(why)
        } else {
            Sent::Failed(why)
        }
    }

    /// Send, and if APNs says the token isn't of the environment the phone
    /// said, try the other one, remembering it when that takes it. A token
    /// that's no good anywhere is dropped.
    pub async fn send_to(&self, db: &anastro_db::Db, r: &Recipient, note: &Notification) -> Sent {
        let sent = self.send(&r.token, r.sandbox, note).await;
        let Sent::BadToken(why) = &sent else {
            return sent;
        };
        if why.starts_with("BadDeviceToken")
            && self.send(&r.token, !r.sandbox, note).await == Sent::Delivered
        {
            if let Err(e) =
                outbox::set_token(db, r.user_id, &r.endpoint_id, &r.token, !r.sandbox).await
            {
                tracing::warn!(error = %e, "remembering a push token's environment");
            }
            return Sent::Delivered;
        }
        tracing::info!(device = %r.endpoint_id, reason = %why, "dropping a push token APNs refused");
        if let Err(e) = outbox::drop_token(db, &r.token).await {
            tracing::warn!(error = %e, "dropping a push token");
        }
        sent
    }
}

/// What the web UI would say of the change (`threadNotice`), if it's still
/// true: the thread waits for you, failed, or finished.
pub fn notice(previous: &str, status: &str, thread: &Thread) -> Option<&'static str> {
    if thread.status.as_deref() != Some(status) {
        return None;
    }
    match status {
        "waiting" if thread.waiting_on.as_deref() == Some("question") => Some("Input needed"),
        "waiting" => Some("Approval needed"),
        "failed" if thread.usage_limit.is_some() => Some("Usage limit reached"),
        "failed" => Some("Thread failed"),
        "idle" if matches!(previous, "running" | "waiting") => Some("Thread completed"),
        _ => None,
    }
}

/// Watch the outbox and send what's due; without the key, drop what no
/// `apid` with it took.
pub fn spawn(app: AppState) {
    let Some(db) = app.db.clone() else {
        return;
    };
    tokio::spawn(async move {
        let Some(apns) = app.push.clone() else {
            loop {
                if let Err(e) = outbox::drop_older(&db, UNSENT_KEPT).await {
                    tracing::debug!(error = %e, "dropping unsent pushes");
                }
                tokio::time::sleep(UNSENT_KEPT).await;
            }
        };
        let mut doorbell = None;
        loop {
            if doorbell.is_none() {
                doorbell = listen(&db).await;
            }
            if let Err(e) = deliver_due(&db, &apns).await {
                tracing::warn!(error = %e, "sending push notifications");
            }
            match doorbell.as_mut() {
                Some(l) => match tokio::time::timeout(POLL, l.recv()).await {
                    Ok(Ok(_)) | Err(_) => {}
                    Ok(Err(e)) => {
                        tracing::debug!(error = %e, "push doorbell");
                        doorbell = None;
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                },
                None => tokio::time::sleep(POLL).await,
            }
        }
    });
}

async fn listen(db: &anastro_db::Db) -> Option<sqlx::postgres::PgListener> {
    let mut l = sqlx::postgres::PgListener::connect_with(db.pool())
        .await
        .ok()?;
    l.listen("anastro_push").await.ok()?;
    Some(l)
}

pub async fn deliver_due(db: &anastro_db::Db, apns: &Apns) -> anyhow::Result<()> {
    loop {
        let due = outbox::due(db, 50).await?;
        if due.is_empty() {
            return Ok(());
        }
        for d in due {
            match tell(db, apns, &d).await {
                Ok(()) => outbox::done(db, d.id).await?,
                Err(e) => {
                    let again = outbox::failed(db, d.id).await?;
                    tracing::warn!(thread = %d.thread_id, error = %e, again, "sending a push notification");
                }
            }
        }
    }
}

/// Tell the thread's people's phones of one change. An error when none of
/// them could be reached and one may be later.
async fn tell(db: &anastro_db::Db, apns: &Apns, d: &outbox::Due) -> anyhow::Result<()> {
    let Some(thread) = threads::get(db, d.thread_id).await? else {
        return Ok(());
    };
    let title = notice(&d.previous, &d.status, &thread);
    // Neither a notice nor a change to anyone's count.
    if title.is_none() && d.previous != "waiting" && d.status != "waiting" {
        return Ok(());
    }
    let mut badges: HashMap<Uuid, i64> = HashMap::new();
    let mut delivered = false;
    let mut failure = None;
    for r in outbox::recipients(db, thread.id).await? {
        let badge = match badges.get(&r.user_id) {
            Some(b) => *b,
            None => {
                let b = outbox::waiting(db, r.user_id).await?;
                badges.insert(r.user_id, b);
                b
            }
        };
        let note = Notification {
            alert: title.map(|title| Alert {
                title: title.to_owned(),
                body: if thread.title.is_empty() {
                    "Untitled".to_owned()
                } else {
                    thread.title.clone()
                },
                thread: Some(thread.id),
                link: Some(format!(
                    "anastro://projects/{}/threads/{}",
                    thread.project_id, thread.id
                )),
            }),
            badge,
        };
        match apns.send_to(db, &r, &note).await {
            Sent::Delivered => delivered = true,
            Sent::BadToken(_) => {}
            Sent::Failed(why) => failure = Some(why),
        }
    }
    match failure {
        Some(why) if !delivered => anyhow::bail!("APNs: {why}"),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn badge_only_has_no_alert() {
        let n = Notification {
            alert: None,
            badge: 2,
        };
        assert_eq!(n.payload(), json!({ "aps": { "badge": 2 } }));
        let t = Uuid::now_v7();
        let n = Notification {
            alert: Some(Alert {
                title: "Approval needed".into(),
                body: "Fix the build".into(),
                thread: Some(t),
                link: Some("anastro://projects/p/threads/t".into()),
            }),
            badge: 1,
        };
        assert_eq!(
            n.payload(),
            json!({
                "aps": {
                    "alert": { "title": "Approval needed", "body": "Fix the build" },
                    "badge": 1,
                    "sound": "default",
                    "thread-id": t.to_string(),
                },
                "link": "anastro://projects/p/threads/t",
            })
        );
    }
}
