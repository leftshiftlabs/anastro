//! Runners' credentials for the workspaces store (§12.3): read-only and
//! scoped to one org's prefix, minted with R2's temporary access credential
//! API or STS `AssumeRole`; and a presigned PUT per pack, which can store
//! only that pack's key and never overwrite it.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use anastro_config::StoreProvider;
use anyhow::{Context, bail};
use serde::Deserialize;
use serde_json::json;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::sigv4::{self, Scope};
use crate::{PresignedPut, Root, TempCredentials, org_prefix, pack_key};

const CLOUDFLARE_API: &str = "https://api.cloudflare.com/client/v4";
/// STS won't issue a session for less. Its session policy independently
/// stops authorization at the requested lease expiry.
const STS_MIN: Duration = Duration::from_secs(900);

pub struct Minter {
    root: Root,
    api_token: Option<String>,
    http: reqwest::Client,
    cloudflare_api: String,
    sts_endpoint: Option<String>,
    gateway: Option<crate::garage::GatewayKey>,
}

impl Minter {
    /// For the workspaces store, with the R2 API token from the secrets.
    pub fn new(root: Root, secrets: &Path) -> anyhow::Result<Self> {
        let gateway = (root.config.provider == StoreProvider::Garage)
            .then(|| crate::garage::GatewayKey::load(secrets, &root.name))
            .transpose()?;
        let api_token = root
            .config
            .temp_credentials
            .as_ref()
            .and_then(|t| t.api_token.as_ref())
            .map(|t| crate::read_secret(secrets, t))
            .transpose()?;
        Ok(Self {
            root,
            api_token,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()?,
            cloudflare_api: CLOUDFLARE_API.into(),
            sts_endpoint: None,
            gateway,
        })
    }

    /// A `garage` store's minter with its gateway key at hand: tests.
    pub fn garage(root: Root, key: crate::garage::GatewayKey) -> anyhow::Result<Self> {
        Ok(Self {
            root,
            api_token: None,
            http: reqwest::Client::new(),
            cloudflare_api: CLOUDFLARE_API.into(),
            sts_endpoint: None,
            gateway: Some(key),
        })
    }

    /// Cloudflare's API somewhere else: tests.
    pub fn with_cloudflare_api(mut self, base: &str) -> Self {
        self.cloudflare_api = base.trim_end_matches('/').into();
        self
    }

    /// STS somewhere else than AWS's regional endpoint (or the store's own,
    /// for an S3-compatible store).
    pub fn with_sts_endpoint(mut self, url: &str) -> Self {
        self.sts_endpoint = Some(url.trim_end_matches('/').into());
        self
    }

    pub fn root(&self) -> &Root {
        &self.root
    }

    /// Read-only credentials for `org`'s objects, valid until `until` or
    /// `temp_credentials.max_ttl` from now, whichever is sooner.
    pub async fn mint(&self, org: Uuid, until: OffsetDateTime) -> anyhow::Result<TempCredentials> {
        let now = OffsetDateTime::now_utc();
        let wanted = Duration::try_from(until - now).unwrap_or_default();
        let ttl = wanted
            .min(self.root.config.max_temp_ttl())
            .max(Duration::from_secs(1));
        let cfg = &self.root.config;
        let prefix = format!("{}{}", cfg.prefix(), org_prefix(org));
        match cfg.provider {
            StoreProvider::Local => Ok(TempCredentials::Local {
                path: cfg.path.clone().context("a local store has a path")?,
                prefix: org_prefix(org),
                expires_at: now + ttl,
            }),
            StoreProvider::R2 => self.r2(prefix, ttl, now).await,
            StoreProvider::S3 => self.sts(org, prefix, ttl, now).await,
            StoreProvider::Garage => {
                let key = self
                    .gateway
                    .as_ref()
                    .context("a garage store's minter has its gateway key")?;
                let expires_at = now + ttl;
                let (access_key_id, secret_access_key) = key.reader(org, expires_at);
                Ok(TempCredentials::S3 {
                    endpoint: self.root.s3_endpoint()?,
                    region: cfg.region().into(),
                    bucket: self.root.bucket()?.into(),
                    prefix,
                    path_style: true,
                    access_key_id,
                    secret_access_key,
                    session_token: None,
                    expires_at,
                })
            }
        }
    }

    async fn r2(
        &self,
        prefix: String,
        ttl: Duration,
        now: OffsetDateTime,
    ) -> anyhow::Result<TempCredentials> {
        let cfg = &self.root.config;
        let token = self.api_token.as_deref().with_context(|| {
            format!(
                "storage.{} has no temp_credentials.api_token",
                self.root.name
            )
        })?;
        let account = cfg
            .account_id
            .as_deref()
            .context("an R2 store has an account_id")?;
        let parent = self.root.sigv4()?.access_key_id.to_owned();
        let bucket = self.root.bucket()?;
        let resp = self
            .http
            .post(format!(
                "{}/accounts/{account}/r2/temp-access-credentials",
                self.cloudflare_api
            ))
            .bearer_auth(token)
            .json(&json!({
                "bucket": bucket,
                "parentAccessKeyId": parent,
                "permission": "object-read-only",
                "ttlSeconds": ttl.as_secs(),
                "prefixes": [prefix],
            }))
            .send()
            .await
            .context("asking Cloudflare for temporary R2 credentials")?;
        let status = resp.status();
        let body: CloudflareResponse = resp
            .json()
            .await
            .with_context(|| format!("Cloudflare answered {status}"))?;
        let Some(r) = body.result.filter(|_| body.success && status.is_success()) else {
            bail!(
                "Cloudflare refused temporary R2 credentials ({status}): {}",
                body.errors
                    .iter()
                    .map(|e| e.message.as_str())
                    .collect::<Vec<_>>()
                    .join("; ")
            );
        };
        Ok(TempCredentials::S3 {
            endpoint: self.root.s3_endpoint()?,
            region: cfg.region().into(),
            bucket: bucket.into(),
            prefix,
            path_style: true,
            access_key_id: r.access_key_id,
            secret_access_key: r.secret_access_key,
            session_token: Some(r.session_token),
            expires_at: now + ttl,
        })
    }

    async fn sts(
        &self,
        org: Uuid,
        prefix: String,
        ttl: Duration,
        now: OffsetDateTime,
    ) -> anyhow::Result<TempCredentials> {
        let cfg = &self.root.config;
        let role = cfg
            .sts_role_arn
            .as_deref()
            .with_context(|| format!("storage.{} has no sts_role_arn", self.root.name))?;
        let bucket = self.root.bucket()?;
        let authorization_until = now + ttl;
        let authorization_until = authorization_until
            .format(&time::format_description::well_known::Rfc3339)
            .context("formatting the credential expiry")?;
        let endpoint = match (&self.sts_endpoint, &cfg.endpoint) {
            (Some(e), _) => e.clone(),
            (None, Some(e)) if !e.contains(".amazonaws.com") => e.trim_end_matches('/').into(),
            _ => format!("https://sts.{}.amazonaws.com", cfg.region()),
        };
        let policy = json!({
            "Version": "2012-10-17",
            "Statement": [
                {
                    "Effect": "Allow",
                    "Action": ["s3:GetObject"],
                    "Resource": [format!("arn:aws:s3:::{bucket}/{prefix}*")],
                    "Condition": { "DateLessThan": { "aws:CurrentTime": authorization_until } },
                },
                {
                    "Effect": "Allow",
                    "Action": ["s3:ListBucket"],
                    "Resource": [format!("arn:aws:s3:::{bucket}")],
                    "Condition": {
                        "StringLike": { "s3:prefix": [format!("{prefix}*")] },
                        "DateLessThan": { "aws:CurrentTime": authorization_until },
                    },
                },
            ],
        });
        let duration = ttl.max(STS_MIN).as_secs();
        let form: Vec<(String, String)> = vec![
            ("Action".into(), "AssumeRole".into()),
            ("Version".into(), "2011-06-15".into()),
            ("RoleArn".into(), role.into()),
            (
                "RoleSessionName".into(),
                format!("anastro-{}", org.simple()),
            ),
            ("DurationSeconds".into(), duration.to_string()),
            ("Policy".into(), policy.to_string()),
        ];
        let body = sigv4::canonical_query(&form);
        let url = reqwest::Url::parse(&endpoint).context("the STS endpoint")?;
        let host = host(&url)?;
        let content_type = "application/x-www-form-urlencoded; charset=utf-8";
        let headers = sigv4::sign_headers(
            &self.root.sigv4()?,
            &Scope {
                region: cfg.region(),
                service: "sts",
            },
            "POST",
            &host,
            "/",
            "",
            &[("content-type", content_type)],
            body.as_bytes(),
            now,
        );
        let mut req = self
            .http
            .post(format!("{endpoint}/"))
            .header("content-type", content_type)
            .body(body);
        for (k, v) in headers {
            req = req.header(k, v);
        }
        let resp = req.send().await.context("calling STS AssumeRole")?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            bail!(
                "STS AssumeRole: {status}: {}",
                tag(&text, "Message").unwrap_or(&text)
            );
        }
        let field = |name| {
            tag(&text, name)
                .map(str::to_owned)
                .with_context(|| format!("STS AssumeRole answered without {name}"))
        };
        let session_expires_at = tag(&text, "Expiration")
            .and_then(|e| {
                OffsetDateTime::parse(e, &time::format_description::well_known::Rfc3339).ok()
            })
            .unwrap_or(now + Duration::from_secs(duration));
        let expires_at = std::cmp::min(session_expires_at, now + ttl);
        Ok(TempCredentials::S3 {
            endpoint: self.root.s3_endpoint()?,
            region: cfg.region().into(),
            bucket: bucket.into(),
            prefix,
            path_style: cfg.path_style(),
            access_key_id: field("AccessKeyId")?,
            secret_access_key: field("SecretAccessKey")?,
            session_token: Some(field("SessionToken")?),
            expires_at,
        })
    }

    /// A URL that stores `pack_id` for `org`, for `ttl`.
    pub fn presign_put(
        &self,
        org: Uuid,
        pack_id: &str,
        ttl: Duration,
    ) -> anyhow::Result<PresignedPut> {
        if !is_id(pack_id) {
            bail!("{pack_id:?} is not a pack ID (BLAKE3, 64 lowercase hex)");
        }
        self.presign_object(&pack_key(org, pack_id), ttl)
    }

    /// A URL that stores one DWFS object, `o/<org>/packs/<id>` or
    /// `o/<org>/snap/<id>` (§12.2), for `ttl`. Both are content-addressed, so
    /// the URL, which can't overwrite, can only ever store those bytes.
    pub fn presign_object(&self, object: &str, ttl: Duration) -> anyhow::Result<PresignedPut> {
        let id = match object.split('/').collect::<Vec<_>>().as_slice() {
            ["o", org, "packs" | "snap", id] if org.parse::<Uuid>().is_ok() && is_id(id) => {
                (*id).to_owned()
            }
            _ => bail!("{object:?} is not a DWFS pack or snapshot key"),
        };
        let now = OffsetDateTime::now_utc();
        let cfg = &self.root.config;
        if cfg.read_only {
            bail!("storage.{} is read-only", self.root.name);
        }
        let key = format!("{}{object}", cfg.prefix());
        let (url, headers) = match cfg.provider {
            StoreProvider::Local => {
                let path = Path::new(cfg.path.as_deref().context("a local store has a path")?)
                    .join(object);
                (format!("file://{}", path.display()), BTreeMap::new())
            }
            StoreProvider::R2 | StoreProvider::S3 | StoreProvider::Garage => {
                let endpoint = reqwest::Url::parse(&self.root.s3_endpoint()?)?;
                let bucket = self.root.bucket()?;
                let (base, host, path) = if cfg.path_style() {
                    let host = host(&endpoint)?;
                    (
                        format!("{}://{host}", endpoint.scheme()),
                        host,
                        format!("/{bucket}/{}", sigv4::encode(&key, false)),
                    )
                } else {
                    let host = format!("{bucket}.{}", host(&endpoint)?);
                    (
                        format!("{}://{host}", endpoint.scheme()),
                        host,
                        format!("/{}", sigv4::encode(&key, false)),
                    )
                };
                let url = sigv4::presign(
                    &self.root.sigv4()?,
                    &Scope {
                        region: cfg.region(),
                        service: "s3",
                    },
                    "PUT",
                    &base,
                    &host,
                    &path,
                    &[("if-none-match", "*")],
                    ttl.as_secs(),
                    now,
                );
                (url, BTreeMap::from([("if-none-match".into(), "*".into())]))
            }
        };
        Ok(PresignedPut {
            pack_id: id,
            url,
            headers,
            expires_at: now + ttl,
        })
    }
}

fn is_id(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn host(url: &reqwest::Url) -> anyhow::Result<String> {
    let host = url.host_str().context("an endpoint has a host")?;
    Ok(match url.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.into(),
    })
}

/// The text of the first `<name>` element: STS's XML is flat enough.
fn tag<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let start = xml.find(&format!("<{name}>"))? + name.len() + 2;
    let len = xml[start..].find(&format!("</{name}>"))?;
    Some(&xml[start..start + len])
}

#[derive(Deserialize)]
struct CloudflareResponse {
    #[serde(default)]
    success: bool,
    #[serde(default)]
    errors: Vec<CloudflareError>,
    result: Option<R2Credentials>,
}

#[derive(Deserialize)]
struct CloudflareError {
    message: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct R2Credentials {
    access_key_id: String,
    secret_access_key: String,
    session_token: String,
}
