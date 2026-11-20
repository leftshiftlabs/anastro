//! How `opd` reaches 1Password: its JavaScript SDK in `anastro-op-sdk`, a
//! unit of its own on a Unix socket (there's no official Rust SDK, and the
//! SDK's WebAssembly can't run where `opd` does), or an org's 1Password
//! Connect server when `connect_url` is set (§19.4). Both answer items as the
//! same JSON: fields with an `id`, a `label`, a `value` and optionally a
//! `section`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use axum::body::Body;
use http_body_util::BodyExt;
use hyper::Request;
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};

use super::{ItemFields, ItemKind, ItemSummary, OpError, Reference, Resolved, Save, Vault};

type Result<T> = std::result::Result<T, OpError>;

/// An item with its values, inside `opd` only.
#[derive(Debug, Clone)]
pub struct Item {
    pub id: String,
    pub title: String,
    pub category: String,
    pub fields: Vec<Field>,
}

#[derive(Debug, Clone)]
pub struct Field {
    pub id: String,
    pub label: String,
    pub section: Option<String>,
    pub value: Option<String>,
}

impl Item {
    fn parse(v: &Value) -> Result<Self> {
        let sections: HashMap<&str, &str> = v["sections"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| Some((s["id"].as_str()?, s["label"].as_str().unwrap_or(""))))
            .collect();
        let fields = v["fields"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|f| {
                let id = f["id"].as_str()?.to_owned();
                let section = f["section"]["label"].as_str().or_else(|| {
                    f["section"]["id"]
                        .as_str()
                        .and_then(|s| sections.get(s).copied())
                });
                Some(Field {
                    label: f["label"].as_str().unwrap_or(&id).to_owned(),
                    id,
                    section: section.filter(|s| !s.is_empty()).map(str::to_owned),
                    value: f["value"].as_str().map(str::to_owned),
                })
            })
            .collect();
        Ok(Self {
            id: str_field(v, "id")?,
            title: str_field(v, "title")?,
            category: v["category"].as_str().unwrap_or("").to_owned(),
            fields,
        })
    }

    pub fn names(&self) -> ItemFields {
        ItemFields {
            id: self.id.clone(),
            title: self.title.clone(),
            category: self.category.clone(),
            fields: self
                .fields
                .iter()
                .map(|f| super::FieldName {
                    id: f.id.clone(),
                    label: f.label.clone(),
                    section: f.section.clone(),
                })
                .collect(),
        }
    }

    /// The field a reference names: by ID or label, in its section if it
    /// names one.
    pub fn field(&self, section: Option<&str>, name: &str) -> Option<&Field> {
        self.fields.iter().find(|f| {
            (f.id == name || f.label == name)
                && section.is_none_or(|s| f.section.as_deref() == Some(s))
        })
    }
}

fn str_field(v: &Value, key: &str) -> Result<String> {
    v[key]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| OpError::failed(format!("1Password's answer has no {key}")))
}

fn summary(v: &Value) -> Option<ItemSummary> {
    Some(ItemSummary {
        id: v["id"].as_str()?.to_owned(),
        title: v["title"].as_str()?.to_owned(),
        category: v["category"].as_str().unwrap_or("").to_owned(),
        tags: v["tags"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t.as_str().map(str::to_owned))
            .collect(),
    })
}

fn vault(v: &Value) -> Option<Vault> {
    Some(Vault {
        id: v["id"].as_str()?.to_owned(),
        name: v["name"].as_str()?.to_owned(),
    })
}

/// The item JSON Connect takes.
pub fn template(save: &Save) -> Value {
    let (category, mut fields) = match save.kind {
        ItemKind::ApiCredential => (
            "API_CREDENTIAL",
            vec![
                json!({ "id": "credential", "type": "CONCEALED", "label": "credential", "value": save.value }),
            ],
        ),
        ItemKind::Password => (
            "PASSWORD",
            vec![
                json!({ "id": "password", "type": "CONCEALED", "purpose": "PASSWORD", "label": "password", "value": save.value }),
            ],
        ),
        ItemKind::SecureNote | ItemKind::Document => (
            "SECURE_NOTE",
            vec![
                json!({ "id": "notesPlain", "type": "STRING", "purpose": "NOTES", "label": "notesPlain", "value": save.value }),
            ],
        ),
    };
    if let (ItemKind::ApiCredential, Some(host)) = (save.kind, &save.host) {
        fields.push(
            json!({ "id": "hostname", "type": "STRING", "label": "hostname", "value": host }),
        );
    }
    if let (false, Some(notes)) = (save.kind.field() == "notesPlain", &save.notes) {
        fields.push(json!({ "id": "notesPlain", "type": "STRING", "purpose": "NOTES", "label": "notesPlain", "value": notes }));
    }
    json!({ "title": save.title, "category": category, "tags": save.tags, "fields": fields })
}

pub enum Backend {
    Sdk(OpSdk),
    Connect(ConnectApi),
}

impl Backend {
    pub async fn vaults(&self, token: &str) -> Result<Vec<Vault>> {
        let v = match self {
            Self::Sdk(s) => s.call("/v1/vaults", json!({ "token": token })).await?,
            Self::Connect(c) => c.get(token, "/v1/vaults").await?,
        };
        Ok(v.as_array()
            .into_iter()
            .flatten()
            .filter_map(vault)
            .collect())
    }

    pub async fn items(&self, token: &str, vault: &Vault) -> Result<Vec<ItemSummary>> {
        let v = match self {
            Self::Sdk(s) => {
                s.call("/v1/items", json!({ "token": token, "vault": vault }))
                    .await?
            }
            Self::Connect(c) => {
                c.get(token, &format!("/v1/vaults/{}/items", vault.id))
                    .await?
            }
        };
        Ok(v.as_array()
            .into_iter()
            .flatten()
            .filter_map(summary)
            .collect())
    }

    /// An item by ID or title.
    pub async fn item(&self, token: &str, vault: &Vault, item: &str) -> Result<Item> {
        let v = match self {
            Self::Sdk(s) => {
                s.call(
                    "/v1/item",
                    json!({ "token": token, "vault": vault, "item": item }),
                )
                .await?
            }
            Self::Connect(c) => {
                let id = match self
                    .items(token, vault)
                    .await?
                    .into_iter()
                    .find(|i| i.id == item || i.title == item)
                {
                    Some(i) => i.id,
                    None => {
                        return Err(OpError::not_found(format!(
                            "no item {item:?} in vault {:?}",
                            vault.name
                        )));
                    }
                };
                c.get(token, &format!("/v1/vaults/{}/items/{id}", vault.id))
                    .await?
            }
        };
        Item::parse(&v)
    }

    pub async fn save(&self, token: &str, vault: &Vault, save: &Save) -> Result<Item> {
        let mut body = template(save);
        let v = match (self, &save.replace) {
            (Self::Sdk(s), _) => {
                s.call(
                    "/v1/save",
                    json!({
                        "token": token,
                        "vault": vault,
                        "title": save.title,
                        "kind": save.kind,
                        "value": save.value,
                        "host": save.host,
                        "tags": save.tags,
                        "notes": save.notes,
                        "replace": save.replace,
                    }),
                )
                .await?
            }
            (Self::Connect(c), None) => {
                body["vault"] = json!({ "id": vault.id });
                c.send(
                    token,
                    reqwest::Method::POST,
                    &format!("/v1/vaults/{}/items", vault.id),
                    &body,
                )
                .await?
            }
            (Self::Connect(c), Some(id)) => {
                body["vault"] = json!({ "id": vault.id });
                body["id"] = json!(id);
                c.send(
                    token,
                    reqwest::Method::PUT,
                    &format!("/v1/vaults/{}/items/{id}", vault.id),
                    &body,
                )
                .await?
            }
        };
        Item::parse(&v)
    }

    /// Values for `references`: through the SDK in one batch, or from
    /// Connect with each vault and item fetched once.
    pub async fn resolve(&self, token: &str, references: &[String]) -> Result<Resolved> {
        if let Self::Sdk(s) = self {
            return s.resolve(token, references).await;
        }
        let mut out = Resolved::default();
        let mut vaults: Option<Vec<Vault>> = None;
        let mut items: HashMap<(String, String), std::result::Result<Item, String>> =
            HashMap::new();
        for text in references {
            let r: Reference = match text.parse() {
                Ok(r) => r,
                Err(e) => {
                    out.errors.insert(text.clone(), e);
                    continue;
                }
            };
            if vaults.is_none() {
                vaults = Some(self.vaults(token).await?);
            }
            let Some(v) = find_vault(vaults.as_deref().unwrap_or_default(), &r.vault) else {
                out.errors.insert(
                    text.clone(),
                    format!("no vault {:?} for this token", r.vault),
                );
                continue;
            };
            let key = (v.id.clone(), r.item.clone());
            if !items.contains_key(&key) {
                let got = match self.item(token, v, &r.item).await {
                    Ok(i) => Ok(i),
                    Err(OpError::NotFound { detail }) => Err(detail),
                    Err(e) => return Err(e),
                };
                items.insert(key.clone(), got);
            }
            match &items[&key] {
                Ok(item) => match item.field(r.section.as_deref(), &r.field) {
                    Some(Field { value: Some(v), .. }) => {
                        out.values.insert(text.clone(), v.clone());
                    }
                    _ => {
                        out.errors.insert(
                            text.clone(),
                            format!("item {:?} has no field {:?}", item.title, r.field),
                        );
                    }
                },
                Err(e) => {
                    out.errors.insert(text.clone(), e.clone());
                }
            }
        }
        Ok(out)
    }
}

/// A vault by ID or name.
pub fn find_vault<'a>(vaults: &'a [Vault], key: &str) -> Option<&'a Vault> {
    vaults
        .iter()
        .find(|v| v.id == key)
        .or_else(|| vaults.iter().find(|v| v.name == key))
}

/// `anastro-op-sdk`: 1Password's JavaScript SDK on a Unix socket. A request
/// carries its token and the helper keeps nothing between requests.
pub struct OpSdk {
    pub socket: PathBuf,
    /// Past the helper's own 30-second deadline.
    pub timeout: Duration,
}

impl OpSdk {
    pub fn new(socket: PathBuf) -> Self {
        Self {
            socket,
            timeout: Duration::from_secs(35),
        }
    }

    async fn call(&self, path: &str, body: Value) -> Result<Value> {
        let unreachable =
            |e: &dyn std::fmt::Display| OpError::failed(format!("reaching anastro-op-sdk: {e}"));
        let req = Request::post(path)
            .header("host", "op-sdk")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .expect("request builds");
        let exchange = async {
            let stream = tokio::net::UnixStream::connect(&self.socket)
                .await
                .map_err(|e| unreachable(&e))?;
            let (mut send, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
                .await
                .map_err(|e| unreachable(&e))?;
            tokio::spawn(conn);
            let resp = send.send_request(req).await.map_err(|e| unreachable(&e))?;
            let status = resp.status();
            let bytes = resp
                .into_body()
                .collect()
                .await
                .map_err(|e| unreachable(&e))?
                .to_bytes();
            Ok::<_, OpError>((status, bytes))
        };
        let (status, bytes) = tokio::time::timeout(self.timeout, exchange)
            .await
            .map_err(|_| OpError::failed("1Password didn't answer in time"))??;
        if status.is_success() {
            serde_json::from_slice(&bytes).map_err(|e| unreachable(&e))
        } else {
            Err(serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| OpError::failed(format!("anastro-op-sdk answered {status}"))))
        }
    }

    /// The SDK resolves `op://` references itself; ones `opd` can't parse
    /// don't reach it.
    async fn resolve(&self, token: &str, references: &[String]) -> Result<Resolved> {
        let mut out = Resolved::default();
        let mut valid = Vec::new();
        for text in references {
            match text.parse::<Reference>() {
                Ok(_) => valid.push(text.clone()),
                Err(e) => {
                    out.errors.insert(text.clone(), e);
                }
            }
        }
        if !valid.is_empty() {
            let got: Resolved = serde_json::from_value(
                self.call(
                    "/v1/resolve",
                    json!({ "token": token, "references": valid }),
                )
                .await?,
            )
            .map_err(OpError::failed)?;
            out.values.extend(got.values);
            out.errors.extend(got.errors);
        }
        Ok(out)
    }
}

/// A 1Password Connect server's REST API.
pub struct ConnectApi {
    pub url: String,
    pub http: reqwest::Client,
}

impl ConnectApi {
    pub fn new(url: &str) -> Self {
        Self {
            url: url.trim_end_matches('/').to_owned(),
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(30))
                .build()
                .expect("http client builds"),
        }
    }

    async fn get(&self, token: &str, path: &str) -> Result<Value> {
        let resp = self
            .http
            .get(format!("{}{path}", self.url))
            .bearer_auth(token)
            .send()
            .await
            .map_err(OpError::failed)?;
        connect_answer(resp).await
    }

    async fn send(
        &self,
        token: &str,
        method: reqwest::Method,
        path: &str,
        body: &Value,
    ) -> Result<Value> {
        let resp = self
            .http
            .request(method, format!("{}{path}", self.url))
            .bearer_auth(token)
            .json(body)
            .send()
            .await
            .map_err(OpError::failed)?;
        connect_answer(resp).await
    }
}

async fn connect_answer(resp: reqwest::Response) -> Result<Value> {
    let status = resp.status().as_u16();
    let retry = resp
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok()?.parse().ok());
    let v: Value = resp.json().await.unwrap_or_default();
    let detail = v["message"].as_str().unwrap_or("").to_owned();
    match status {
        200..=299 => Ok(v),
        401 | 403 => Err(OpError::Auth { detail }),
        404 => Err(OpError::NotFound { detail }),
        429 => Err(OpError::RateLimited {
            retry_after: retry.unwrap_or(60),
        }),
        _ => Err(OpError::Failed {
            detail: format!("{status} {detail}"),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_and_fields() {
        let item = Item::parse(&json!({
            "id": "i1", "title": "Stripe", "category": "API_CREDENTIAL",
            "sections": [{ "id": "s1", "label": "keys" }],
            "fields": [
                { "id": "credential", "label": "credential", "value": "sk_1" },
                { "id": "f2", "label": "live", "value": "sk_2", "section": { "id": "s1" } },
            ],
        }))
        .unwrap();
        assert_eq!(
            item.field(None, "credential").unwrap().value.as_deref(),
            Some("sk_1")
        );
        assert_eq!(
            item.field(Some("keys"), "live").unwrap().value.as_deref(),
            Some("sk_2")
        );
        assert!(item.field(Some("other"), "live").is_none());
        assert!(
            !serde_json::to_string(&item.names())
                .unwrap()
                .contains("sk_")
        );
    }
}
