//! AWS Signature Version 4, which R2, S3 and STS all take. Written here
//! rather than taken from `object_store` because a pack's presigned PUT has
//! to sign `If-None-Match: *` (so the URL can never overwrite, §12.3), and
//! `object_store`'s signer signs no headers but `host`. [`verify`] checks a
//! request's signature, as the `garage` store's gateway does (§12.5).

use std::collections::HashSet;

use ring::{digest, hmac};
use time::OffsetDateTime;
use unicode_normalization::UnicodeNormalization;

/// SHA-256 of nothing, a body-less request's payload hash.
pub const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

pub struct Credentials<'a> {
    pub access_key_id: &'a str,
    pub secret_access_key: &'a str,
    pub session_token: Option<&'a str>,
}

pub struct Scope<'a> {
    pub region: &'a str,
    pub service: &'a str,
}

/// A presigned URL (query-string authentication, `UNSIGNED-PAYLOAD`).
/// `headers` are signed besides `host` (lowercase names): whoever uses the
/// URL must send them as they are.
#[allow(clippy::too_many_arguments)]
pub fn presign(
    creds: &Credentials,
    scope: &Scope,
    method: &str,
    base: &str,
    host: &str,
    path: &str,
    headers: &[(&str, &str)],
    expires_secs: u64,
    now: OffsetDateTime,
) -> String {
    let (date, stamp) = stamps(now);
    let credential = format!(
        "{}/{date}/{}/{}/aws4_request",
        creds.access_key_id, scope.region, scope.service
    );
    let mut signed: Vec<(String, String)> = vec![("host".into(), host.into())];
    signed.extend(headers.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    signed.sort();
    let names = signed
        .iter()
        .map(|(k, _)| k.as_str())
        .collect::<Vec<_>>()
        .join(";");
    let mut query = vec![
        ("X-Amz-Algorithm".to_owned(), "AWS4-HMAC-SHA256".to_owned()),
        ("X-Amz-Credential".into(), credential),
        ("X-Amz-Date".into(), stamp.clone()),
        ("X-Amz-Expires".into(), expires_secs.to_string()),
        ("X-Amz-SignedHeaders".into(), names.clone()),
    ];
    if let Some(token) = creds.session_token {
        query.push(("X-Amz-Security-Token".into(), token.into()));
    }
    let query = canonical_query(&query);
    let request = canonical_request(method, path, &query, &signed, &names, "UNSIGNED-PAYLOAD");
    let signature = signature(creds.secret_access_key, scope, &date, &stamp, &request);
    format!("{base}{path}?{query}&X-Amz-Signature={signature}")
}

/// Headers that authenticate a request with `body` (`Authorization`,
/// `x-amz-date`, `x-amz-content-sha256` and the session token), to send
/// with `headers`, which are signed too.
#[allow(clippy::too_many_arguments)]
pub fn sign_headers(
    creds: &Credentials,
    scope: &Scope,
    method: &str,
    host: &str,
    path: &str,
    query: &str,
    headers: &[(&str, &str)],
    body: &[u8],
    now: OffsetDateTime,
) -> Vec<(String, String)> {
    let payload = hex(digest::digest(&digest::SHA256, body).as_ref());
    sign_headers_with_payload(
        creds, scope, method, host, path, query, headers, &payload, now,
    )
}

/// [`sign_headers`] for a body whose SHA-256 (hex) or `UNSIGNED-PAYLOAD` is
/// `payload`, to send it without holding it.
#[allow(clippy::too_many_arguments)]
pub fn sign_headers_with_payload(
    creds: &Credentials,
    scope: &Scope,
    method: &str,
    host: &str,
    path: &str,
    query: &str,
    headers: &[(&str, &str)],
    payload: &str,
    now: OffsetDateTime,
) -> Vec<(String, String)> {
    let (date, stamp) = stamps(now);
    let payload = payload.to_owned();
    let mut out = vec![
        ("x-amz-date".to_owned(), stamp.clone()),
        ("x-amz-content-sha256".to_owned(), payload.clone()),
    ];
    if let Some(token) = creds.session_token {
        out.push(("x-amz-security-token".into(), token.into()));
    }
    let mut signed: Vec<(String, String)> = vec![("host".into(), host.into())];
    signed.extend(out.iter().cloned());
    signed.extend(headers.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    signed.sort();
    let names = signed
        .iter()
        .map(|(k, _)| k.as_str())
        .collect::<Vec<_>>()
        .join(";");
    let request = canonical_request(method, path, query, &signed, &names, &payload);
    let signature = signature(creds.secret_access_key, scope, &date, &stamp, &request);
    out.push((
        "authorization".into(),
        format!(
            "AWS4-HMAC-SHA256 Credential={}/{date}/{}/{}/aws4_request, SignedHeaders={names}, Signature={signature}",
            creds.access_key_id, scope.region, scope.service
        ),
    ));
    out
}

fn canonical_request(
    method: &str,
    path: &str,
    query: &str,
    headers: &[(String, String)],
    names: &str,
    payload: &str,
) -> String {
    let headers: String = headers.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
    format!("{method}\n{path}\n{query}\n{headers}\n{names}\n{payload}")
}

fn signature(secret: &str, scope: &Scope, date: &str, stamp: &str, request: &str) -> String {
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{stamp}\n{date}/{}/{}/aws4_request\n{}",
        scope.region,
        scope.service,
        hex(digest::digest(&digest::SHA256, request.as_bytes()).as_ref())
    );
    let mut key = format!("AWS4{secret}").into_bytes();
    for part in [date, scope.region, scope.service, "aws4_request"] {
        key = mac(&key, part.as_bytes());
    }
    hex(&mac(&key, to_sign.as_bytes()))
}

fn mac(key: &[u8], data: &[u8]) -> Vec<u8> {
    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), data)
        .as_ref()
        .to_vec()
}

/// A request as it arrived after HTTP parsing. `path` and `query` are still
/// percent-encoded. The HTTP server lowercases header names before this point.
pub struct Incoming<'a> {
    pub method: &'a str,
    pub path: &'a str,
    pub query: &'a str,
    pub headers: &'a [(String, String)],
}

impl Incoming<'_> {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

/// The one wire representation the Garage gateway admits. Validation rejects
/// every spelling that would change if SigV4, policy code, `reqwest`, or Garage
/// decoded and encoded it again.
pub struct Canonical<'a> {
    incoming: Incoming<'a>,
    signed_query: String,
    forward_query: String,
    query_pairs: Vec<(String, String)>,
    bucket: Option<String>,
    key: Option<String>,
}

impl Canonical<'_> {
    pub fn method(&self) -> &str {
        self.incoming.method
    }

    pub fn path(&self) -> &str {
        self.incoming.path
    }

    /// The canonical query target to forward. These are the same bytes used
    /// in the signed canonical request. Presigned requests retain their
    /// signature pair, but this gateway never forwards them as-is.
    pub fn query(&self) -> &str {
        &self.forward_query
    }

    pub fn query_pairs(&self) -> &[(String, String)] {
        &self.query_pairs
    }

    pub fn headers(&self) -> &[(String, String)] {
        self.incoming.headers
    }

    pub fn bucket(&self) -> Option<&str> {
        self.bucket.as_deref()
    }

    pub fn key(&self) -> Option<&str> {
        self.key.as_deref()
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.incoming.header(name)
    }
}

/// Validate the request target and headers before reading credentials or
/// making an authorization decision.
pub fn canonicalize(req: Incoming<'_>) -> Result<Canonical<'_>, Refused> {
    if req.method.is_empty()
        || !req
            .method
            .bytes()
            .all(|b| b.is_ascii_uppercase() && b.is_ascii_alphabetic())
    {
        return Err(Refused::NonCanonical("method"));
    }

    let mut header_names = HashSet::new();
    for (name, value) in req.headers {
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err(Refused::NonCanonical("header name"));
        }
        if !header_names.insert(name.as_str()) {
            return Err(Refused::NonCanonical("duplicate header"));
        }
        if value.is_empty()
            || value.trim() != value
            || value.contains("  ")
            || value.bytes().any(|b| b < b' ' || b == 0x7f)
        {
            return Err(Refused::NonCanonical("header value"));
        }
    }
    let host = req
        .header("host")
        .ok_or(Refused::NonCanonical("one Host header is required"))?;
    if host != host.to_ascii_lowercase()
        || host.bytes().any(|b| !b.is_ascii_graphic())
        || host.contains(['@', '/', '\\', '?', '#'])
        || host.ends_with('.')
    {
        return Err(Refused::NonCanonical("Host authority"));
    }

    let (bucket, key) = canonical_path(req.path)?;
    let query_pairs = canonical_query_pairs(req.query)?;
    let signature = query_pairs
        .iter()
        .position(|(name, _)| name == "X-Amz-Signature");
    if req.header("authorization").is_some() && signature.is_some() {
        return Err(Refused::NonCanonical("two authentication forms"));
    }
    let (signed_query, forward_query) = if let Some(index) = signature {
        if index + 1 != query_pairs.len() {
            return Err(Refused::NonCanonical("presigned query order"));
        }
        let pairs = &query_pairs[..index];
        let base = canonical_query(pairs);
        let (_, value) = &query_pairs[index];
        let expected = if base.is_empty() {
            format!("X-Amz-Signature={value}")
        } else {
            format!("{base}&X-Amz-Signature={value}")
        };
        if req.query != expected {
            return Err(Refused::NonCanonical("presigned query"));
        }
        (base, req.query.to_owned())
    } else {
        let expected = canonical_query(&query_pairs);
        if req.query != canonical_wire_query(&query_pairs) {
            return Err(Refused::NonCanonical("query"));
        }
        (expected.clone(), expected)
    };

    Ok(Canonical {
        incoming: req,
        signed_query,
        forward_query,
        query_pairs,
        bucket,
        key,
    })
}

/// Who signed a request, and how: what [`parse`] reads before the secret is
/// known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signer {
    pub access_key_id: String,
    pub region: String,
    pub service: String,
    /// A presigned URL rather than an `Authorization` header.
    pub presigned: bool,
    date: String,
    stamp: String,
    signed_headers: String,
    signature: String,
    /// Presigned: valid until.
    expires: Option<OffsetDateTime>,
}

impl Signer {
    pub fn signs(&self, name: &str) -> bool {
        self.signed_headers.split(';').any(|signed| signed == name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    #[error("the request isn't signed with AWS4-HMAC-SHA256")]
    Unsigned,
    #[error("malformed signature: {0}")]
    Malformed(&'static str),
    #[error("non-canonical request: {0}")]
    NonCanonical(&'static str),
    #[error("streaming (aws-chunked) payloads aren't accepted")]
    Streaming,
    #[error("the request's time is too far from the server's")]
    Skewed,
    #[error("the presigned URL has expired")]
    Expired,
    #[error("the signature doesn't match")]
    Mismatch,
}

/// How far a signed request's time may be from ours, as S3 allows.
const SKEW: time::Duration = time::Duration::minutes(15);

/// Who signed `req`, from its `Authorization` header or presigned query.
pub fn parse(req: &Canonical) -> Result<Signer, Refused> {
    if let Some(auth) = req.header("authorization") {
        let rest = auth
            .strip_prefix("AWS4-HMAC-SHA256 ")
            .ok_or(Refused::Unsigned)?;
        let [credential, names, sig] = rest.split(", ").collect::<Vec<_>>()[..] else {
            return Err(Refused::Malformed("Authorization fields"));
        };
        let credential = credential
            .strip_prefix("Credential=")
            .ok_or(Refused::Malformed("Credential"))?;
        let names = names
            .strip_prefix("SignedHeaders=")
            .ok_or(Refused::Malformed("SignedHeaders"))?;
        let sig = sig
            .strip_prefix("Signature=")
            .ok_or(Refused::Malformed("Signature"))?;
        let stamp = req
            .header("x-amz-date")
            .ok_or(Refused::Malformed("no x-amz-date"))?;
        return signer(credential, names, sig, stamp, None);
    }
    let q = req.query_pairs();
    let get = |name: &str| q.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str());
    if get("X-Amz-Algorithm") != Some("AWS4-HMAC-SHA256") {
        return Err(Refused::Unsigned);
    }
    let expires: i64 = get("X-Amz-Expires")
        .and_then(|e| e.parse().ok())
        .filter(|e| (1..=604_800).contains(e))
        .ok_or(Refused::Malformed("X-Amz-Expires"))?;
    const PRESIGNED: &[&str] = &[
        "X-Amz-Algorithm",
        "X-Amz-Credential",
        "X-Amz-Date",
        "X-Amz-Expires",
        "X-Amz-Security-Token",
        "X-Amz-Signature",
        "X-Amz-SignedHeaders",
    ];
    if q.iter()
        .any(|(name, _)| name.starts_with("X-Amz-") && !PRESIGNED.contains(&name.as_str()))
    {
        return Err(Refused::Malformed("unknown X-Amz query parameter"));
    }
    signer(
        get("X-Amz-Credential").ok_or(Refused::Malformed("no X-Amz-Credential"))?,
        get("X-Amz-SignedHeaders").ok_or(Refused::Malformed("no X-Amz-SignedHeaders"))?,
        get("X-Amz-Signature").ok_or(Refused::Malformed("no X-Amz-Signature"))?,
        get("X-Amz-Date").ok_or(Refused::Malformed("no X-Amz-Date"))?,
        Some(expires),
    )
}

fn signer(
    credential: &str,
    names: &str,
    signature: &str,
    stamp: &str,
    expires: Option<i64>,
) -> Result<Signer, Refused> {
    if signature.len() != 64
        || !signature
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    {
        return Err(Refused::Malformed("Signature"));
    }
    let [key, date, region, service, "aws4_request"] =
        credential.split('/').collect::<Vec<_>>()[..]
    else {
        return Err(Refused::Malformed("Credential"));
    };
    let at = parse_stamp(stamp).ok_or(Refused::Malformed("date"))?;
    if !stamp.starts_with(date) {
        return Err(Refused::Malformed(
            "the credential's date isn't the request's",
        ));
    }
    let split: Vec<&str> = names.split(';').collect();
    if split.is_empty()
        || split.iter().any(|name| {
            name.is_empty()
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
        || split.windows(2).any(|names| names[0] >= names[1])
    {
        return Err(Refused::Malformed("SignedHeaders isn't canonical"));
    }
    if !split.contains(&"host") {
        return Err(Refused::Malformed("host isn't signed"));
    }
    Ok(Signer {
        access_key_id: key.into(),
        region: region.into(),
        service: service.into(),
        presigned: expires.is_some(),
        date: date.into(),
        stamp: stamp.into(),
        signed_headers: names.into(),
        signature: signature.into(),
        expires: expires.map(|e| at + time::Duration::seconds(e)),
    })
}

/// Whether `secret` signed `req` as `signer` says, at `now`.
pub fn verify(
    req: &Canonical,
    signer: &Signer,
    secret: &str,
    now: OffsetDateTime,
) -> Result<(), Refused> {
    let at = parse_stamp(&signer.stamp).ok_or(Refused::Malformed("date"))?;
    match signer.expires {
        Some(until) if now > until => return Err(Refused::Expired),
        Some(_) if at > now + SKEW => return Err(Refused::Skewed),
        None if (at - now).abs() > SKEW => return Err(Refused::Skewed),
        _ => {}
    }
    let mut headers = Vec::new();
    for name in signer.signed_headers.split(';') {
        let values: Vec<&str> = req
            .headers()
            .iter()
            .filter(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
            .collect();
        if values.is_empty() {
            return Err(Refused::Malformed("a signed header is missing"));
        }
        headers.push((name.to_owned(), values.join(",")));
    }
    let (query, payload) = if signer.presigned {
        let pairs = &req.query_pairs()[..req.query_pairs().len() - 1];
        debug_assert_eq!(canonical_query(pairs), req.signed_query);
        (req.signed_query.clone(), "UNSIGNED-PAYLOAD".to_owned())
    } else {
        let payload = req
            .header("x-amz-content-sha256")
            .ok_or(Refused::Malformed("no x-amz-content-sha256"))?;
        if payload.starts_with("STREAMING-") {
            return Err(Refused::Streaming);
        }
        (req.signed_query.clone(), payload.to_owned())
    };
    let request = canonical_request(
        req.method(),
        req.path(),
        &query,
        &headers,
        &signer.signed_headers,
        &payload,
    );
    let expected = signature(
        secret,
        &Scope {
            region: &signer.region,
            service: &signer.service,
        },
        &signer.date,
        &signer.stamp,
        &request,
    );
    let (a, b) = (expected.as_bytes(), signer.signature.as_bytes());
    if a.len() == b.len() && a.iter().zip(b).fold(0, |d, (x, y)| d | (x ^ y)) == 0 {
        Ok(())
    } else {
        Err(Refused::Mismatch)
    }
}

/// `20130524T000000Z`.
fn parse_stamp(s: &str) -> Option<OffsetDateTime> {
    let b = s.as_bytes();
    if b.len() != 16 || b[8] != b'T' || b[15] != b'Z' {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<u32>().ok();
    let date = time::Date::from_calendar_date(
        n(0..4)? as i32,
        time::Month::try_from(n(4..6)? as u8).ok()?,
        n(6..8)? as u8,
    )
    .ok()?;
    let t = time::Time::from_hms(n(9..11)? as u8, n(11..13)? as u8, n(13..15)? as u8).ok()?;
    Some(time::PrimitiveDateTime::new(date, t).assume_utc())
}

fn canonical_path(path: &str) -> Result<(Option<String>, Option<String>), Refused> {
    let rest = path
        .strip_prefix('/')
        .ok_or(Refused::NonCanonical("path"))?;
    if rest.is_empty() {
        return Ok((None, None));
    }
    let mut segments = Vec::new();
    for raw in rest.split('/') {
        if raw.is_empty() {
            return Err(Refused::NonCanonical("empty path segment"));
        }
        let decoded = decode_component(raw)?;
        if matches!(decoded.as_str(), "." | "..") {
            return Err(Refused::NonCanonical("dot path segment"));
        }
        if decoded.contains(['/', '\\']) {
            return Err(Refused::NonCanonical("encoded path separator"));
        }
        if encode(&decoded, true) != raw {
            return Err(Refused::NonCanonical("path encoding"));
        }
        segments.push(decoded);
    }
    let bucket = segments.remove(0);
    let key = (!segments.is_empty()).then(|| segments.join("/"));
    Ok((Some(bucket), key))
}

fn canonical_query_pairs(query: &str) -> Result<Vec<(String, String)>, Refused> {
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let mut seen = HashSet::new();
    let mut pairs = Vec::new();
    for pair in query.split('&') {
        let (raw_name, raw_value, has_equals) = pair
            .split_once('=')
            .map_or((pair, "", false), |(name, value)| (name, value, true));
        if raw_name.is_empty() {
            return Err(Refused::NonCanonical("empty query name"));
        }
        let name = decode_component(raw_name)?;
        let value = decode_component(raw_value)?;
        if !has_equals && !VALUELESS_SUBRESOURCES.contains(&name.as_str()) {
            return Err(Refused::NonCanonical("query pair"));
        }
        if has_equals && value.is_empty() && VALUELESS_SUBRESOURCES.contains(&name.as_str()) {
            return Err(Refused::NonCanonical("valueless subresource"));
        }
        if !seen.insert(name.clone()) {
            return Err(Refused::NonCanonical("duplicate query name"));
        }
        if encode(&name, true) != raw_name || encode(&value, true) != raw_value {
            return Err(Refused::NonCanonical("query encoding"));
        }
        pairs.push((name, value));
    }
    Ok(pairs)
}

/// AWS clients put these empty S3 subresources on the wire without `=`, but
/// SigV4 represents them with `=`. Only the valueless wire spelling is
/// admitted, and the signed spelling is the one forwarded to Garage.
const VALUELESS_SUBRESOURCES: &[&str] = &[
    "acl",
    "analytics",
    "cors",
    "delete",
    "inventory",
    "legal-hold",
    "lifecycle",
    "location",
    "logging",
    "metrics",
    "notification",
    "object-lock",
    "policy",
    "replication",
    "requestPayment",
    "restore",
    "select",
    "tagging",
    "torrent",
    "uploads",
    "versioning",
    "versions",
    "website",
];

fn canonical_wire_query(pairs: &[(String, String)]) -> String {
    let mut pairs: Vec<_> = pairs
        .iter()
        .map(|(name, value)| {
            (
                encode(name, true),
                encode(value, true),
                value.is_empty() && VALUELESS_SUBRESOURCES.contains(&name.as_str()),
            )
        })
        .collect();
    pairs.sort_by(|left, right| (&left.0, &left.1).cmp(&(&right.0, &right.1)));
    pairs
        .into_iter()
        .map(|(name, value, valueless)| {
            if valueless {
                name
            } else {
                format!("{name}={value}")
            }
        })
        .collect::<Vec<_>>()
        .join("&")
}

fn decode_component(raw: &str) -> Result<String, Refused> {
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = raw
                .get(i + 1..i + 3)
                .ok_or(Refused::NonCanonical("percent escape"))?;
            if !hex
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'A'..=b'F'))
            {
                return Err(Refused::NonCanonical("percent escape"));
            }
            decoded.push(
                u8::from_str_radix(hex, 16).map_err(|_| Refused::NonCanonical("percent escape"))?,
            );
            i += 3;
        } else {
            if !(bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'-' | b'_' | b'.' | b'~'))
            {
                return Err(Refused::NonCanonical("unescaped component byte"));
            }
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(decoded).map_err(|_| Refused::NonCanonical("UTF-8"))?;
    if decoded.chars().any(char::is_control) || decoded.nfc().ne(decoded.chars()) {
        return Err(Refused::NonCanonical("Unicode"));
    }
    Ok(decoded)
}

/// Decode a value whose URL spelling must be the canonical SigV4 spelling.
/// This is also used for `encoding-type=url` fields in ListObjectsV2 XML.
pub fn decode_canonical(raw: &str) -> Result<String, Refused> {
    let decoded = decode_component(raw)?;
    if encode(&decoded, true) != raw {
        return Err(Refused::NonCanonical("URI encoding"));
    }
    Ok(decoded)
}

/// Validate a decoded S3 key or list prefix under the same segment rules as a
/// canonical request path. A prefix may end in `/`; a complete key may not.
pub fn validate_key_path(value: &str, prefix: bool) -> Result<(), Refused> {
    let value = if prefix {
        value.strip_suffix('/').unwrap_or(value)
    } else {
        value
    };
    if value.is_empty() {
        return Err(Refused::NonCanonical("empty key"));
    }
    for segment in value.split('/') {
        if segment.is_empty() {
            return Err(Refused::NonCanonical("empty key segment"));
        }
        if matches!(segment, "." | "..") || segment.contains('\\') {
            return Err(Refused::NonCanonical("key segment"));
        }
        if segment.chars().any(char::is_control) || segment.nfc().ne(segment.chars()) {
            return Err(Refused::NonCanonical("key Unicode"));
        }
    }
    Ok(())
}

/// Validate the decoded, opaque state carried between ListObjectsV2 pages.
pub fn validate_continuation_token(value: &str) -> Result<(), Refused> {
    if value.is_empty() || value.len() > 4096 {
        return Err(Refused::NonCanonical("continuation token length"));
    }
    if value.chars().any(char::is_control) || value.nfc().ne(value.chars()) {
        return Err(Refused::NonCanonical("continuation token Unicode"));
    }
    Ok(())
}

fn stamps(now: OffsetDateTime) -> (String, String) {
    let now = now.to_offset(time::UtcOffset::UTC);
    let date = format!(
        "{:04}{:02}{:02}",
        now.year(),
        u8::from(now.month()),
        now.day()
    );
    let stamp = format!(
        "{date}T{:02}{:02}{:02}Z",
        now.hour(),
        now.minute(),
        now.second()
    );
    (date, stamp)
}

/// Sorted by name, names and values percent-encoded.
pub fn canonical_query(pairs: &[(String, String)]) -> String {
    let mut pairs: Vec<(String, String)> = pairs
        .iter()
        .map(|(k, v)| (encode(k, true), encode(v, true)))
        .collect();
    pairs.sort();
    pairs
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

/// SigV4's URI encoding: everything but unreserved characters, and `/`
/// too unless it separates path segments.
pub fn encode(s: &str, slash: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric()
            || matches!(b, b'-' | b'_' | b'.' | b'~')
            || (b == b'/' && !slash)
        {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const AWS: Credentials = Credentials {
        access_key_id: "AKIAIOSFODNN7EXAMPLE",
        secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
        session_token: None,
    };
    const S3: Scope = Scope {
        region: "us-east-1",
        service: "s3",
    };

    fn may_24_2013() -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(1_369_353_600).unwrap()
    }

    /// AWS's own example of a presigned URL (S3 API reference,
    /// "Authenticating Requests: Using Query Parameters").
    #[test]
    fn presigned_url_matches_aws_example() {
        let url = presign(
            &AWS,
            &S3,
            "GET",
            "https://examplebucket.s3.amazonaws.com",
            "examplebucket.s3.amazonaws.com",
            "/test.txt",
            &[],
            86400,
            may_24_2013(),
        );
        assert!(
            url.ends_with(
                "&X-Amz-Signature=aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404"
            ),
            "{url}"
        );
        assert!(url.contains(
            "X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20130524%2Fus-east-1%2Fs3%2Faws4_request"
        ));
    }

    fn incoming<'a>(
        method: &'a str,
        url: &'a str,
        headers: &'a [(String, String)],
    ) -> Canonical<'a> {
        let rest = url.split_once("://").map_or(url, |(_, r)| r);
        let path_query = &rest[rest.find('/').unwrap()..];
        let (path, query) = path_query.split_once('?').unwrap_or((path_query, ""));
        canonicalize(Incoming {
            method,
            path,
            query,
            headers,
        })
        .unwrap()
    }

    fn raw<'a>(
        method: &'a str,
        url: &'a str,
        headers: &'a [(String, String)],
    ) -> Result<Canonical<'a>, Refused> {
        let (path, query) = url.split_once('?').unwrap_or((url, ""));
        canonicalize(Incoming {
            method,
            path,
            query,
            headers,
        })
    }

    #[test]
    fn canonical_request_representation_is_unique() {
        let host = vec![("host".to_owned(), "garage.example:7448".to_owned())];
        let canonical = raw(
            "GET",
            "/bucket/%C3%A9?delimiter=%2F&list-type=2&prefix=o%2F",
            &host,
        )
        .unwrap();
        assert_eq!(canonical.bucket(), Some("bucket"));
        assert_eq!(canonical.key(), Some("é"));
        assert_eq!(canonical.query_pairs()[0], ("delimiter".into(), "/".into()));
        let delete = raw("POST", "/bucket?delete", &host).unwrap();
        assert_eq!(delete.query(), "delete=");
        assert_eq!(delete.query_pairs(), &[("delete".into(), String::new())]);

        for path in [
            "/bucket//key",
            "/bucket/key/",
            "/bucket/./key",
            "/bucket/../key",
            "/bucket/key\\other",
            "/bucket/key%2Fother",
            "/bucket/key%5Cother",
            "/bucket/%65",
            "/bucket/%c3%A9",
            "/bucket/%FF",
            "/bucket/%00",
            "/bucket/e%CC%81",
            "/bucket/key#fragment",
        ] {
            assert!(
                matches!(raw("GET", path, &host), Err(Refused::NonCanonical(_))),
                "accepted path {path:?}"
            );
        }
        for query in [
            "a=1&a=2",
            "b=2&a=1",
            "a=+",
            "a=%2b",
            "a=%41",
            "a=%FF",
            "a=%00",
            "a=e%CC%81",
            "a",
            "delete=",
            "a=1&&b=2",
        ] {
            let url = format!("/bucket/key?{query}");
            assert!(
                matches!(raw("GET", &url, &host), Err(Refused::NonCanonical(_))),
                "accepted query {query:?}"
            );
        }
    }

    #[test]
    fn duplicate_folded_and_mixed_case_headers_are_rejected() {
        let cases = [
            vec![
                ("host".to_owned(), "h".to_owned()),
                ("host".to_owned(), "other".to_owned()),
            ],
            vec![("Host".to_owned(), "h".to_owned())],
            vec![("host".to_owned(), "Garage.Example".to_owned())],
            vec![("host".to_owned(), "user@garage.example".to_owned())],
            vec![
                ("host".to_owned(), "h".to_owned()),
                ("x-test".to_owned(), " folded".to_owned()),
            ],
            vec![
                ("host".to_owned(), "h".to_owned()),
                ("x-test".to_owned(), "a\tb".to_owned()),
            ],
            vec![
                ("host".to_owned(), "h".to_owned()),
                ("x-test".to_owned(), "a  b".to_owned()),
            ],
        ];
        for headers in cases {
            assert!(matches!(
                raw("GET", "/bucket/key", &headers),
                Err(Refused::NonCanonical(_))
            ));
        }
        let host = vec![("host".to_owned(), "h".to_owned())];
        assert!(matches!(
            raw("get", "/bucket/key", &host),
            Err(Refused::NonCanonical("method"))
        ));
    }

    #[test]
    fn signature_confusion_spellings_fail_before_verification() {
        let now = OffsetDateTime::now_utc();
        let mut headers = sign_headers(
            &AWS,
            &S3,
            "GET",
            "h",
            "/bucket/a%2Bb",
            "list-type=2&prefix=o%2F",
            &[],
            b"",
            now,
        );
        headers.push(("host".into(), "h".into()));
        let canonical = raw("GET", "/bucket/a%2Bb?list-type=2&prefix=o%2F", &headers).unwrap();
        let signer = parse(&canonical).unwrap();
        verify(&canonical, &signer, AWS.secret_access_key, now).unwrap();

        for url in [
            "/bucket/a+b?list-type=2&prefix=o%2F",
            "/bucket/a%2bb?list-type=2&prefix=o%2F",
            "/bucket/a%2Bb?prefix=o%2F&list-type=2",
            "/bucket/a%2Bb?list-type=2&prefix=o/",
            "/bucket/a%2Bb?list-type=2&prefix=o%2F&prefix=o%2Fother",
        ] {
            assert!(
                matches!(raw("GET", url, &headers), Err(Refused::NonCanonical(_))),
                "accepted collision {url:?}"
            );
        }

        let mut delete_headers =
            sign_headers(&AWS, &S3, "POST", "h", "/bucket", "delete=", &[], b"", now);
        delete_headers.push(("host".into(), "h".into()));
        let delete = raw("POST", "/bucket?delete", &delete_headers).unwrap();
        let delete_signer = parse(&delete).unwrap();
        verify(&delete, &delete_signer, AWS.secret_access_key, now).unwrap();
    }

    #[test]
    fn verifies_what_it_signs_and_refuses_changes() {
        let now = OffsetDateTime::now_utc();
        let signed = sign_headers(
            &AWS,
            &S3,
            "GET",
            "127.0.0.1:7448",
            "/b/o/a%20b",
            "list-type=2&prefix=o%2F",
            &[("range", "bytes=0-9")],
            b"",
            now,
        );
        let mut headers: Vec<(String, String)> = signed.clone();
        headers.push(("host".into(), "127.0.0.1:7448".into()));
        headers.push(("range".into(), "bytes=0-9".into()));
        let req = incoming("GET", "/b/o/a%20b?list-type=2&prefix=o%2F", &headers);
        let who = parse(&req).unwrap();
        assert_eq!(who.access_key_id, "AKIAIOSFODNN7EXAMPLE");
        assert!(!who.presigned);
        verify(&req, &who, AWS.secret_access_key, now).unwrap();
        assert_eq!(
            verify(&req, &who, "another secret", now),
            Err(Refused::Mismatch)
        );
        let other = incoming("GET", "/b/o/a%20b?list-type=2&prefix=o%2Fx", &headers);
        assert_eq!(
            verify(&other, &who, AWS.secret_access_key, now),
            Err(Refused::Mismatch)
        );
        let late = now + time::Duration::minutes(20);
        assert_eq!(
            verify(&req, &who, AWS.secret_access_key, late),
            Err(Refused::Skewed)
        );
        let mut ranged = headers.clone();
        ranged.retain(|(k, _)| k != "range");
        ranged.push(("range".into(), "bytes=0-99".into()));
        let req = incoming("GET", "/b/o/a%20b?list-type=2&prefix=o%2F", &ranged);
        assert_eq!(
            verify(&req, &who, AWS.secret_access_key, now),
            Err(Refused::Mismatch)
        );
    }

    #[test]
    fn verifies_presigned_urls_until_they_expire() {
        let now = OffsetDateTime::now_utc();
        let url = presign(
            &AWS,
            &S3,
            "PUT",
            "http://127.0.0.1:7448",
            "127.0.0.1:7448",
            "/b/o/x/packs/ab",
            &[("if-none-match", "*")],
            300,
            now,
        );
        let headers = vec![
            ("host".to_owned(), "127.0.0.1:7448".to_owned()),
            ("if-none-match".to_owned(), "*".to_owned()),
        ];
        let req = incoming("PUT", &url, &headers);
        let who = parse(&req).unwrap();
        assert!(who.presigned);
        verify(&req, &who, AWS.secret_access_key, now).unwrap();
        assert_eq!(
            verify(
                &req,
                &who,
                AWS.secret_access_key,
                now + time::Duration::seconds(301)
            ),
            Err(Refused::Expired)
        );
        let get = incoming("GET", &url, &headers);
        assert_eq!(
            verify(&get, &who, AWS.secret_access_key, now),
            Err(Refused::Mismatch)
        );
        let bare = vec![headers[0].clone()];
        let req = incoming("PUT", &url, &bare);
        assert_eq!(
            verify(&req, &who, AWS.secret_access_key, now),
            Err(Refused::Malformed("a signed header is missing"))
        );
    }

    #[test]
    fn refuses_streaming_payloads_and_unsigned_requests() {
        let headers = vec![("host".to_owned(), "h".to_owned())];
        assert_eq!(
            parse(&incoming("GET", "/b/k", &headers)),
            Err(Refused::Unsigned)
        );
        let now = OffsetDateTime::now_utc();
        let mut signed = sign_headers_with_payload(
            &AWS,
            &S3,
            "PUT",
            "h",
            "/b/k",
            "",
            &[],
            "STREAMING-AWS4-HMAC-SHA256-PAYLOAD",
            now,
        );
        signed.push(("host".into(), "h".into()));
        let req = incoming("PUT", "/b/k", &signed);
        let who = parse(&req).unwrap();
        assert_eq!(
            verify(&req, &who, AWS.secret_access_key, now),
            Err(Refused::Streaming)
        );
    }

    /// AWS's example of a signed GET with a range (same reference, "Header
    /// based authentication": GET Object).
    #[test]
    fn signed_headers_match_aws_example() {
        let headers = sign_headers(
            &AWS,
            &S3,
            "GET",
            "examplebucket.s3.amazonaws.com",
            "/test.txt",
            "",
            &[("range", "bytes=0-9")],
            b"",
            may_24_2013(),
        );
        let auth = &headers
            .iter()
            .find(|(k, _)| k == "authorization")
            .unwrap()
            .1;
        assert_eq!(
            auth,
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, SignedHeaders=host;range;x-amz-content-sha256;x-amz-date, Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );
    }
}
