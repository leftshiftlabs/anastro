//! Client for the anastro-agents sidecar's internal API (§14.9), generated
//! at build time from `api/openapi/agents.json`: `anastrod` never embeds a
//! JavaScript runtime, it calls the sidecar on its own node.

#![allow(clippy::all)]

include!(concat!(env!("OUT_DIR"), "/agents.rs"));

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("agents sidecar: {0}")]
    Http(#[from] reqwest::Error),
    /// The sidecar answered with an error; `problem` is its RFC 9457 body.
    #[error("agents sidecar: {status}: {}", problem.as_ref().and_then(|p| p.detail.as_deref()).unwrap_or(""))]
    Status {
        status: u16,
        problem: Option<Problem>,
    },
}

#[derive(Clone)]
pub struct Client {
    base: String,
    token: String,
    http: reqwest::Client,
}

impl Client {
    /// Run a Messages generation through Claude Code's subscription runtime.
    /// The token is sent only to the authenticated, node-local sidecar.
    pub async fn claude_messages(
        &self,
        token: &str,
        body: &serde_json::Value,
    ) -> Result<reqwest::Response, Error> {
        Ok(self
            .http
            .post(format!("{}/claude/messages", self.base))
            .bearer_auth(&self.token)
            .header("anastro-claude-token", token)
            .json(body)
            .send()
            .await?)
    }

    /// Run a Messages generation through Antigravity's own agent (`agy acp`).
    /// `credential` is the sign-in `agy --login` wrote, as one line of JSON;
    /// `session` names a thread, whose native session carries on between requests.
    pub async fn antigravity_messages(
        &self,
        credential: &str,
        account: uuid::Uuid,
        session: Option<&str>,
        body: &serde_json::Value,
    ) -> Result<reqwest::Response, Error> {
        let mut req = self
            .http
            .post(format!("{}/antigravity/messages", self.base))
            .bearer_auth(&self.token)
            .header("anastro-antigravity-credential", credential)
            .header("anastro-antigravity-account", account.to_string());
        if let Some(session) = session {
            req = req.header("anastro-antigravity-session", session);
        }
        Ok(req.json(body).send().await?)
    }

    /// The models an Antigravity account offers, as its agent lists them:
    /// `{"plan": .., "models": [{"id", "name", "efforts": [..]}]}`.
    pub async fn antigravity_models(
        &self,
        credential: &str,
        account: uuid::Uuid,
    ) -> Result<serde_json::Value, Error> {
        let res = self
            .http
            .post(format!("{}/antigravity/models", self.base))
            .bearer_auth(&self.token)
            .header("anastro-antigravity-credential", credential)
            .header("anastro-antigravity-account", account.to_string())
            .send()
            .await?;
        Ok(check(res).await?.json().await?)
    }

    /// Start `agy --login` on this node: `{"id", "url"}`, the Google link to open.
    pub async fn antigravity_login(&self) -> Result<serde_json::Value, Error> {
        let res = self
            .http
            .post(format!("{}/antigravity/logins", self.base))
            .bearer_auth(&self.token)
            .send()
            .await?;
        Ok(check(res).await?.json().await?)
    }

    /// Give a login the code Antigravity's page showed: `{"credential", "plan"}` once it signs in.
    pub async fn antigravity_login_code(
        &self,
        id: &str,
        code: &str,
    ) -> Result<serde_json::Value, Error> {
        let res = self
            .http
            .post(format!("{}/antigravity/logins/{id}", self.base))
            .bearer_auth(&self.token)
            .json(&serde_json::json!({ "code": code }))
            .send()
            .await?;
        Ok(check(res).await?.json().await?)
    }

    pub async fn antigravity_login_cancel(&self, id: &str) -> Result<(), Error> {
        let res = self
            .http
            .delete(format!("{}/antigravity/logins/{id}", self.base))
            .bearer_auth(&self.token)
            .send()
            .await?;
        check(res).await.map(drop)
    }

    /// `base` is the sidecar's URL, `http://127.0.0.1:7445` by default.
    pub fn new(base: impl Into<String>, token: impl Into<String>) -> Self {
        let token = token.into();
        assert!(token.len() >= 32, "agents sidecar token is too short");
        Self {
            base: base.into().trim_end_matches('/').to_owned(),
            token,
            http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .build()
                .expect("agents HTTP client builds"),
        }
    }
}

async fn check(res: reqwest::Response) -> Result<reqwest::Response, Error> {
    if res.status().is_success() {
        return Ok(res);
    }
    let status = res.status().as_u16();
    let problem = res.json::<Problem>().await.ok();
    Err(Error::Status { status, problem })
}
