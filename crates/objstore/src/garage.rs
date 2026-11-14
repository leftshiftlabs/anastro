//! A `garage` store's credentials and what each may do (§12.5). The gateway
//! in front of Garage accepts only these: every secret is an HMAC of its
//! access key under the store's gateway key, so the gateway, `apid` and
//! `schedd` derive the same ones and nobody keeps a list.
//!
//! - `root.<store>`: `schedd`'s and `apid`'s, everything in the bucket;
//!   presigned URLs it signs may only store a DWFS object that isn't there.
//! - `r.<org>.<until>.<nonce>`: a runner's, reads under `o/<org>/` until
//!   `until` (Unix seconds).

use std::path::Path;

use anyhow::Context;
use ring::hmac;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::sigv4::hex;

/// Where a store's gateway key is in the node's secrets.
pub fn gateway_key_ref(store: &str) -> anastro_config::SecretRef {
    format!("secret:storage/{store}/gateway_key")
        .parse()
        .expect("store names make secret paths")
}

#[derive(Clone)]
pub struct GatewayKey(hmac::Key);

impl GatewayKey {
    pub fn new(key: &[u8]) -> Self {
        Self(hmac::Key::new(hmac::HMAC_SHA256, key))
    }

    pub fn load(secrets: &Path, store: &str) -> anyhow::Result<Self> {
        let key = crate::read_secret(secrets, &gateway_key_ref(store))
            .with_context(|| format!("storage.{store}'s gateway key"))?;
        anyhow::ensure!(
            key.len() >= 32,
            "storage.{store}'s gateway key is shorter than 32 characters"
        );
        Ok(Self::new(key.as_bytes()))
    }

    fn secret(&self, access_key_id: &str) -> String {
        let tag = hmac::sign(
            &self.0,
            format!("anastro garage credential v1\n{access_key_id}").as_bytes(),
        );
        hex(tag.as_ref())
    }

    /// The store's root credentials.
    pub fn root(&self, store: &str) -> (String, String) {
        let id = format!("root.{store}");
        let secret = self.secret(&id);
        (id, secret)
    }

    /// Read-only credentials for `org`'s objects until `until`.
    pub fn reader(&self, org: Uuid, until: OffsetDateTime) -> (String, String) {
        let nonce = &Uuid::new_v4().simple().to_string()[..12];
        let id = format!("r.{}.{}.{nonce}", org.simple(), until.unix_timestamp());
        let secret = self.secret(&id);
        (id, secret)
    }

    /// What `access_key_id` may do, and its secret to check the signature
    /// with; `None` if it isn't one of the store's or has expired.
    pub fn grant(
        &self,
        store: &str,
        access_key_id: &str,
        now: OffsetDateTime,
    ) -> Option<(Grant, String)> {
        let grant = if access_key_id == format!("root.{store}") {
            Grant::Root
        } else {
            let mut parts = access_key_id.split('.');
            let (Some("r"), Some(org), Some(until), Some(_), None) = (
                parts.next(),
                parts.next(),
                parts.next(),
                parts.next(),
                parts.next(),
            ) else {
                return None;
            };
            let until = OffsetDateTime::from_unix_timestamp(until.parse().ok()?).ok()?;
            if now >= until {
                return None;
            }
            Grant::Reader {
                org: org.parse().ok()?,
            }
        };
        Some((grant, self.secret(access_key_id)))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grant {
    Root,
    Reader { org: Uuid },
}

/// What the gateway does with a request it has authenticated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Access {
    /// Re-sign and pass it on.
    Forward {
        /// A reader's canonical org prefix. The gateway checks every key in a
        /// ListObjectsV2 answer against it before returning the XML.
        list_prefix: Option<String>,
    },
    /// Store `key` only if nothing is there, after checking its content ID.
    PutOnce { key: String, object: PutObject },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PutObject {
    Pack([u8; 32]),
    Snapshot([u8; 32]),
}

/// List parameters a reader may send (ListObjectsV2).
const LIST_PARAMS: &[&str] = &[
    "list-type",
    "prefix",
    "delimiter",
    "continuation-token",
    "start-after",
    "max-keys",
    "encoding-type",
    "fetch-owner",
];

/// Whether `grant` may make this request to `expected_bucket`. `bucket`, `key`,
/// and `query` have already passed SigV4 canonicalization.
pub fn authorize_canonical(
    grant: Grant,
    presigned: bool,
    expected_bucket: &str,
    method: &str,
    bucket: Option<&str>,
    key: Option<&str>,
    query: &[(String, String)],
) -> Result<Access, &'static str> {
    if bucket != Some(expected_bucket) {
        return Err("no such bucket");
    }
    let params = || query.iter().filter(|(k, _)| !k.starts_with("X-Amz-"));
    if presigned {
        // Only `Minter::presign_object`'s URLs: one DWFS object, stored once.
        if grant != Grant::Root || method != "PUT" || params().next().is_some() {
            return Err("a presigned URL may only store a DWFS object");
        }
        let key = key.ok_or("no key")?.to_owned();
        let object = match key.split('/').collect::<Vec<_>>()[..] {
            ["o", org, kind @ ("packs" | "snap"), id]
                if org.parse::<Uuid>().is_ok() && is_id(id) =>
            {
                if kind == "packs" {
                    PutObject::Pack(parse_id(id))
                } else {
                    PutObject::Snapshot(parse_id(id))
                }
            }
            _ => return Err("a presigned URL may only store a DWFS object"),
        };
        return Ok(Access::PutOnce { key, object });
    }
    match grant {
        Grant::Root => Ok(Access::Forward { list_prefix: None }),
        Grant::Reader { org } => {
            let prefix = crate::org_prefix(org);
            match (method, key) {
                ("GET" | "HEAD", Some(key)) if params().next().is_none() => {
                    if key.starts_with(&prefix) {
                        Ok(Access::Forward { list_prefix: None })
                    } else {
                        Err("outside the org's prefix")
                    }
                }
                ("GET", None) => {
                    if params().any(|(k, _)| !LIST_PARAMS.contains(&k.as_str()))
                        || !params().any(|(k, v)| k == "list-type" && v == "2")
                    {
                        return Err("readers may only list objects (ListObjectsV2)");
                    }
                    let listed = params()
                        .find(|(k, _)| k == "prefix")
                        .map(|(_, v)| v.as_str());
                    if !listed.is_some_and(|p| p.starts_with(&prefix)) {
                        return Err("outside the org's prefix");
                    }
                    let param = |name: &str| {
                        params()
                            .find(|(key, _)| key == name)
                            .map(|(_, value)| value.as_str())
                    };
                    if param("delimiter").is_some_and(|value| value != "/") {
                        return Err("the list delimiter isn't canonical");
                    }
                    if param("start-after").is_some_and(|value| !value.starts_with(&prefix)) {
                        return Err("start-after is outside the org's prefix");
                    }
                    if param("start-after").is_some() && param("continuation-token").is_some() {
                        return Err("start-after conflicts with continuation-token");
                    }
                    if param("continuation-token").is_some_and(|value| {
                        crate::sigv4::validate_continuation_token(value).is_err()
                    }) {
                        return Err("invalid continuation-token");
                    }
                    if param("max-keys").is_some_and(|value| {
                        value
                            .parse::<u16>()
                            .ok()
                            .filter(|n| *n <= 1000 && n.to_string() == value)
                            .is_none()
                    }) {
                        return Err("invalid max-keys");
                    }
                    if param("encoding-type").is_some_and(|value| value != "url") {
                        return Err("invalid encoding-type");
                    }
                    if param("fetch-owner").is_some_and(|value| !matches!(value, "true" | "false"))
                    {
                        return Err("invalid fetch-owner");
                    }
                    Ok(Access::Forward {
                        list_prefix: Some(prefix),
                    })
                }
                _ => Err("read-only credentials"),
            }
        }
    }
}

fn is_id(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn parse_id(s: &str) -> [u8; 32] {
    let mut out = [0; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).expect("checked by is_id");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const B: &str = "anastro-workspaces";
    const ID: &str = "ab00000000000000000000000000000000000000000000000000000000000000";

    fn q(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn authorize(
        grant: Grant,
        presigned: bool,
        expected_bucket: &str,
        method: &str,
        path: &str,
        query: &[(String, String)],
    ) -> Result<Access, &'static str> {
        let rest = path.strip_prefix('/').ok_or("not a path")?;
        let (bucket, key) = rest
            .split_once('/')
            .map_or((Some(rest), None), |(bucket, key)| {
                (Some(bucket), Some(key))
            });
        authorize_canonical(
            grant,
            presigned,
            expected_bucket,
            method,
            bucket,
            key,
            query,
        )
    }

    #[test]
    fn credentials_derive_and_expire() {
        let key = GatewayKey::new(b"0123456789abcdef0123456789abcdef");
        let now = OffsetDateTime::now_utc();
        let (root, secret) = key.root("workspaces");
        assert_eq!(
            key.grant("workspaces", &root, now),
            Some((Grant::Root, secret))
        );
        assert_eq!(key.grant("other", &root, now), None);
        let org = Uuid::new_v4();
        let until = now + time::Duration::minutes(5);
        let (id, secret) = key.reader(org, until);
        assert_eq!(
            key.grant("workspaces", &id, now),
            Some((Grant::Reader { org }, secret.clone()))
        );
        assert_eq!(key.grant("workspaces", &id, until), None);
        let other = GatewayKey::new(b"another key, just as long as that one");
        assert_ne!(other.grant("workspaces", &id, now).unwrap().1, secret);
        // A reader's expiry is in its signed key: changing it changes the secret.
        let later = id.replace(
            &until.unix_timestamp().to_string(),
            &(until.unix_timestamp() + 3600).to_string(),
        );
        assert_ne!(key.grant("workspaces", &later, now).unwrap().1, secret);
        assert_eq!(key.grant("workspaces", "AKIAEXAMPLE", now), None);
    }

    #[test]
    fn readers_read_their_org_only() {
        let org = Uuid::new_v4();
        let r = Grant::Reader { org };
        let own = format!("/{B}/o/{org}/packs/{ID}");
        let theirs = format!("/{B}/o/{}/packs/{ID}", Uuid::new_v4());
        assert_eq!(
            authorize(r, false, B, "GET", &own, &[]),
            Ok(Access::Forward { list_prefix: None })
        );
        assert_eq!(
            authorize(r, false, B, "HEAD", &own, &[]),
            Ok(Access::Forward { list_prefix: None })
        );
        assert!(authorize(r, false, B, "GET", &theirs, &[]).is_err());
        assert!(authorize(r, false, B, "PUT", &own, &[]).is_err());
        assert!(authorize(r, false, B, "DELETE", &own, &[]).is_err());
        assert!(authorize(r, false, B, "GET", &own, &q(&[("uploads", "")])).is_err());
        assert!(authorize(r, false, B, "GET", &format!("/other/o/{org}/x"), &[]).is_err());
        let enc = format!("/{B}/o%2F{org}%2Fpacks%2F{ID}");
        assert!(authorize(r, false, B, "GET", &enc, &[]).is_err());

        let list = |prefix: &str| q(&[("list-type", "2"), ("prefix", prefix)]);
        let bucket = format!("/{B}");
        assert_eq!(
            authorize(
                r,
                false,
                B,
                "GET",
                &bucket,
                &list(&format!("o/{org}/packs/"))
            ),
            Ok(Access::Forward {
                list_prefix: Some(format!("o/{org}/")),
            })
        );
        assert!(authorize(r, false, B, "GET", &bucket, &list("o/")).is_err());
        assert!(authorize(r, false, B, "GET", &bucket, &q(&[("list-type", "2")])).is_err());
        assert!(
            authorize(
                r,
                false,
                B,
                "GET",
                &bucket,
                &q(&[("prefix", &format!("o/{org}/"))])
            )
            .is_err()
        );
        assert!(authorize(r, false, B, "GET", "/", &[]).is_err());
        // A reader's URL is no more than its headers.
        assert!(authorize(r, true, B, "PUT", &own, &[]).is_err());
    }

    #[test]
    fn reader_list_state_stays_in_its_canonical_org_scope() {
        let org = Uuid::new_v4();
        let r = Grant::Reader { org };
        let bucket = format!("/{B}");
        let prefix = format!("o/{org}/");
        let list = |extra: &[(&str, &str)]| {
            let mut query = vec![("list-type", "2"), ("prefix", prefix.as_str())];
            query.extend_from_slice(extra);
            q(&query)
        };
        assert!(authorize(r, false, B, "GET", &bucket, &list(&[("delimiter", "/")])).is_ok());
        for query in [
            list(&[("delimiter", "\\")]),
            list(&[("start-after", "o/another/key")]),
            list(&[("continuation-token", "")]),
            list(&[("continuation-token", &"x".repeat(4097))]),
            list(&[
                ("start-after", &format!("{prefix}a")),
                ("continuation-token", "t"),
            ]),
            list(&[("max-keys", "010")]),
            list(&[("max-keys", "1001")]),
            list(&[("encoding-type", "xml")]),
            list(&[("fetch-owner", "yes")]),
        ] {
            assert!(
                authorize(r, false, B, "GET", &bucket, &query).is_err(),
                "accepted {query:?}"
            );
        }
    }

    #[test]
    fn presigned_urls_only_store_dwfs_objects_once() {
        let org = Uuid::new_v4();
        let root = Grant::Root;
        let pack = format!("/{B}/o/{org}/packs/{ID}");
        let Ok(Access::PutOnce {
            key,
            object: PutObject::Pack(id),
        }) = authorize(root, true, B, "PUT", &pack, &[])
        else {
            panic!("a pack's presigned PUT")
        };
        assert_eq!(key, format!("o/{org}/packs/{ID}"));
        assert_eq!(id[0], 0xab);
        let snap = format!("/{B}/o/{org}/snap/{ID}");
        assert!(matches!(
            authorize(root, true, B, "PUT", &snap, &[]),
            Ok(Access::PutOnce {
                object: PutObject::Snapshot(_),
                ..
            })
        ));
        assert!(authorize(root, true, B, "GET", &pack, &[]).is_err());
        assert!(authorize(root, true, B, "DELETE", &pack, &[]).is_err());
        let other = format!("/{B}/o/{org}/pd/{ID}");
        assert!(authorize(root, true, B, "PUT", &other, &[]).is_err());
        let part = q(&[("partNumber", "1"), ("uploadId", "x")]);
        assert!(authorize(root, true, B, "PUT", &pack, &part).is_err());
        // With the root's header signature, anything in the bucket.
        assert_eq!(
            authorize(root, false, B, "DELETE", &pack, &[]),
            Ok(Access::Forward { list_prefix: None })
        );
        assert!(authorize(root, false, B, "GET", "/another", &[]).is_err());
    }
}
