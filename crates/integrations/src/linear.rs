//! Linear (docs/board-automation.md §10.2): the org's Linear app, through
//! Linear's GraphQL API. Its token comes from the OAuth client credentials
//! grant, so it acts as the app, not a person: comments and state changes
//! show as the app's.

use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use time::OffsetDateTime;

pub const API_URL: &str = "https://api.linear.app";

#[derive(Debug, thiserror::Error)]
pub enum LinearError {
    #[error("couldn't reach Linear: {0}")]
    Http(#[from] reqwest::Error),
    #[error("Linear refused the app's credentials: {0}")]
    Unauthorized(String),
    #[error("Linear: {0}")]
    Api(String),
    #[error("Linear's answer couldn't be read: {0}")]
    Decode(String),
}

pub type Result<T> = std::result::Result<T, LinearError>;

/// An app token, and when it expires.
#[derive(Debug, Clone)]
pub struct Token {
    pub access_token: String,
    pub expires_at: Option<OffsetDateTime>,
    pub scopes: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Organization {
    pub id: String,
    pub name: String,
    #[serde(rename = "urlKey")]
    pub url_key: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Team {
    pub id: String,
    pub key: String,
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct State {
    pub id: String,
    pub name: String,
    /// `triage`, `backlog`, `unstarted`, `started`, `completed`, `canceled`.
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub position: f64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Label {
    pub name: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct Labels {
    #[serde(default)]
    pub nodes: Vec<Label>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct User {
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TeamRef {
    pub id: String,
    pub key: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Issue {
    pub id: String,
    /// `ENG-42`.
    pub identifier: String,
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    pub url: String,
    pub state: State,
    pub team: TeamRef,
    #[serde(default)]
    pub labels: Labels,
    #[serde(default)]
    pub assignee: Option<User>,
    #[serde(rename = "updatedAt", with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

impl Issue {
    /// Done or canceled.
    pub fn closed(&self) -> bool {
        matches!(self.state.kind.as_str(), "completed" | "canceled")
    }
}

const ISSUE_FIELDS: &str = "id identifier title description url updatedAt \
    state { id name type position } team { id key } labels { nodes { name } } assignee { email name }";

/// A webhook made for the app: its ID and signing secret.
#[derive(Debug, Clone, Deserialize)]
pub struct Webhook {
    pub id: String,
    #[serde(default)]
    pub secret: Option<String>,
}

pub struct Linear {
    http: reqwest::Client,
    pub api_url: String,
}

impl Default for Linear {
    fn default() -> Self {
        Self::new(API_URL)
    }
}

impl Linear {
    pub fn new(api_url: &str) -> Self {
        Self {
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(30))
                .user_agent(concat!("anastro/", env!("CARGO_PKG_VERSION")))
                .build()
                .expect("http client builds"),
            api_url: api_url.trim_end_matches('/').to_owned(),
        }
    }

    /// An app token by the client credentials grant: `read`, `write`, and
    /// `admin` to register the webhook (granted only if the app may).
    pub async fn app_token(
        &self,
        client_id: &str,
        client_secret: &str,
        admin: bool,
    ) -> Result<Token> {
        let scope = if admin {
            "read,write,admin"
        } else {
            "read,write"
        };
        let res = self
            .http
            .post(format!("{}/oauth/token", self.api_url))
            .form(&[
                ("grant_type", "client_credentials"),
                ("client_id", client_id),
                ("client_secret", client_secret),
                ("scope", scope),
            ])
            .send()
            .await?;
        let status = res.status();
        let body: Value = res.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            let why = body["error_description"]
                .as_str()
                .or(body["error"].as_str())
                .unwrap_or("no reason given")
                .to_owned();
            return Err(LinearError::Unauthorized(why));
        }
        let access_token = body["access_token"]
            .as_str()
            .ok_or_else(|| LinearError::Decode("no access_token".into()))?
            .to_owned();
        let expires_at = body["expires_in"]
            .as_i64()
            .map(|s| OffsetDateTime::now_utc() + time::Duration::seconds(s));
        let scopes = body["scope"]
            .as_str()
            .unwrap_or(scope)
            .split([',', ' '])
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        Ok(Token {
            access_token,
            expires_at,
            scopes,
        })
    }

    async fn graphql(&self, token: &str, op: &str, query: &str, variables: Value) -> Result<Value> {
        let res = self
            .http
            .post(format!("{}/graphql", self.api_url))
            .bearer_auth(token)
            .json(&json!({ "operationName": op, "query": query, "variables": variables }))
            .send()
            .await?;
        let status = res.status();
        let body: Value = res
            .json()
            .await
            .map_err(|e| LinearError::Decode(e.to_string()))?;
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(LinearError::Unauthorized("the token was refused".into()));
        }
        if let Some(errors) = body["errors"].as_array().filter(|e| !e.is_empty()) {
            let msg = errors
                .iter()
                .filter_map(|e| e["message"].as_str())
                .collect::<Vec<_>>()
                .join("; ");
            return Err(LinearError::Api(msg));
        }
        if !status.is_success() {
            return Err(LinearError::Api(format!("HTTP {status}")));
        }
        Ok(body["data"].clone())
    }

    fn decode<T: serde::de::DeserializeOwned>(v: Value) -> Result<T> {
        serde_json::from_value(v).map_err(|e| LinearError::Decode(e.to_string()))
    }

    pub async fn organization(&self, token: &str) -> Result<Organization> {
        let d = self
            .graphql(
                token,
                "Organization",
                "query Organization { organization { id name urlKey } }",
                json!({}),
            )
            .await?;
        Self::decode(d["organization"].clone())
    }

    pub async fn teams(&self, token: &str) -> Result<Vec<Team>> {
        let d = self
            .graphql(
                token,
                "Teams",
                "query Teams { teams(first: 250) { nodes { id key name } } }",
                json!({}),
            )
            .await?;
        Self::decode(d["teams"]["nodes"].clone())
    }

    /// A team's workflow states, in their order.
    pub async fn states(&self, token: &str, team: &str) -> Result<Vec<State>> {
        let d = self
            .graphql(
                token,
                "States",
                "query States($team: String!) { team(id: $team) { states { nodes { id name type position } } } }",
                json!({ "team": team }),
            )
            .await?;
        let mut states: Vec<State> = Self::decode(d["team"]["states"]["nodes"].clone())?;
        states.sort_by(|a, b| a.position.total_cmp(&b.position));
        Ok(states)
    }

    /// A team's issues updated since `since` (all of them without), every page
    /// (up to ten of a hundred), oldest update first.
    pub async fn issues(
        &self,
        token: &str,
        team: &str,
        since: Option<OffsetDateTime>,
    ) -> Result<Vec<Issue>> {
        let mut filter = json!({ "team": { "id": { "eq": team } } });
        if let Some(s) = since {
            let at = s
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap_or_default();
            filter["updatedAt"] = json!({ "gt": at });
        }
        let query = format!(
            "query Issues($filter: IssueFilter, $after: String) {{ issues(first: 100, after: $after, filter: $filter, orderBy: updatedAt) \
             {{ nodes {{ {ISSUE_FIELDS} }} pageInfo {{ hasNextPage endCursor }} }} }}"
        );
        let mut out: Vec<Issue> = Vec::new();
        let mut after: Option<String> = None;
        for _ in 0..10 {
            let d = self
                .graphql(
                    token,
                    "Issues",
                    &query,
                    json!({ "filter": filter, "after": after }),
                )
                .await?;
            let mut page: Vec<Issue> = Self::decode(d["issues"]["nodes"].clone())?;
            out.append(&mut page);
            let info = &d["issues"]["pageInfo"];
            if info["hasNextPage"].as_bool() != Some(true) {
                break;
            }
            after = info["endCursor"].as_str().map(str::to_owned);
        }
        out.sort_by_key(|i| i.updated_at);
        Ok(out)
    }

    /// One issue, by its ID or identifier (`ENG-42`).
    pub async fn issue(&self, token: &str, id: &str) -> Result<Option<Issue>> {
        let query = format!("query Issue($id: String!) {{ issue(id: $id) {{ {ISSUE_FIELDS} }} }}");
        match self
            .graphql(token, "Issue", &query, json!({ "id": id }))
            .await
        {
            Ok(d) if d["issue"].is_null() => Ok(None),
            Ok(d) => Ok(Some(Self::decode(d["issue"].clone())?)),
            Err(LinearError::Api(m)) if m.to_ascii_lowercase().contains("not found") => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Open issues of these teams whose title has `q`.
    pub async fn search(&self, token: &str, teams: &[String], q: &str) -> Result<Vec<Issue>> {
        let query = format!(
            "query Search($filter: IssueFilter) {{ issues(first: 10, filter: $filter, orderBy: updatedAt) {{ nodes {{ {ISSUE_FIELDS} }} }} }}"
        );
        let filter = json!({
            "team": { "id": { "in": teams } },
            "title": { "containsIgnoreCase": q },
            "state": { "type": { "nin": ["completed", "canceled"] } },
        });
        let d = self
            .graphql(token, "Search", &query, json!({ "filter": filter }))
            .await?;
        Self::decode(d["issues"]["nodes"].clone())
    }

    /// Comment on an issue, as the app: the comment's ID.
    pub async fn comment(&self, token: &str, issue: &str, body: &str) -> Result<String> {
        let d = self
            .graphql(
                token,
                "Comment",
                "mutation Comment($issue: String!, $body: String!) { commentCreate(input: { issueId: $issue, body: $body }) { success comment { id } } }",
                json!({ "issue": issue, "body": body }),
            )
            .await?;
        d["commentCreate"]["comment"]["id"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| LinearError::Api("the comment wasn't made".into()))
    }

    /// Move an issue to a workflow state, as the app.
    pub async fn set_state(&self, token: &str, issue: &str, state: &str) -> Result<Issue> {
        let query = format!(
            "mutation SetState($issue: String!, $state: String!) {{ issueUpdate(id: $issue, input: {{ stateId: $state }}) {{ success issue {{ {ISSUE_FIELDS} }} }} }}"
        );
        let d = self
            .graphql(
                token,
                "SetState",
                &query,
                json!({ "issue": issue, "state": state }),
            )
            .await?;
        Self::decode(d["issueUpdate"]["issue"].clone())
    }

    /// Register a webhook for every public team's issues (needs `admin`).
    pub async fn create_webhook(&self, token: &str, url: &str) -> Result<Webhook> {
        let d = self
            .graphql(
                token,
                "CreateWebhook",
                "mutation CreateWebhook($url: String!) { webhookCreate(input: { url: $url, resourceTypes: [\"Issue\"], allPublicTeams: true, label: \"Anastro\" }) { success webhook { id secret } } }",
                json!({ "url": url }),
            )
            .await?;
        Self::decode(d["webhookCreate"]["webhook"].clone())
    }

    pub async fn delete_webhook(&self, token: &str, id: &str) -> Result<()> {
        self.graphql(
            token,
            "DeleteWebhook",
            "mutation DeleteWebhook($id: String!) { webhookDelete(id: $id) { success } }",
            json!({ "id": id }),
        )
        .await?;
        Ok(())
    }
}

/// Whether `signature` (`Linear-Signature`: hex) is the webhook secret's
/// HMAC-SHA256 of `body`.
pub fn verify_webhook(secret: &str, body: &[u8], signature: &str) -> bool {
    if secret.is_empty() {
        return false;
    }
    let Ok(sig) = data_encoding::HEXLOWER_PERMISSIVE.decode(signature.trim().as_bytes()) else {
        return false;
    };
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret.as_bytes());
    ring::hmac::verify(&key, body, &sig).is_ok()
}

/// Sign a body as Linear does (for tests and fakes).
pub fn sign_webhook(secret: &str, body: &[u8]) -> String {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret.as_bytes());
    data_encoding::HEXLOWER.encode(ring::hmac::sign(&key, body).as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webhook_signatures() {
        let sig = sign_webhook("s3cret", b"{}");
        assert!(verify_webhook("s3cret", b"{}", &sig));
        assert!(!verify_webhook("s3cret", b"{ }", &sig));
        assert!(!verify_webhook("", b"{}", &sig));
        assert!(!verify_webhook("s3cret", b"{}", "zz"));
    }
}
