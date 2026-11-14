//! AWS Signature Version 4, which R2, S3 and STS all take. Written here
//! rather than taken from `object_store` because a pack's presigned PUT has
//! to sign `If-None-Match: *` (so the URL can never overwrite, §12.3), and
//! `object_store`'s signer signs no headers but `host`. [`verify`] checks a
//! request's signature, as the `garage` store's gateway does (§12.5).

use ring::{digest, hmac};
use time::OffsetDateTime;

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
    let headers: String = headers
        .iter()
        .map(|(k, v)| format!("{k}:{}\n", v.trim()))
        .collect();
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

/// A request as it arrived, to check its signature: `path` and `query` as
/// sent (still percent-encoded), header names lowercase.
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

    /// The query's pairs, decoded.
    pub fn query_pairs(&self) -> Vec<(String, String)> {
        self.query
            .split('&')
            .filter(|p| !p.is_empty())
            .map(|p| {
                let (k, v) = p.split_once('=').unwrap_or((p, ""));
                (decode(k), decode(v))
            })
            .collect()
    }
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

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    #[error("the request isn't signed with AWS4-HMAC-SHA256")]
    Unsigned,
    #[error("malformed signature: {0}")]
    Malformed(&'static str),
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
pub fn parse(req: &Incoming) -> Result<Signer, Refused> {
    if let Some(auth) = req.header("authorization") {
        let rest = auth
            .strip_prefix("AWS4-HMAC-SHA256 ")
            .ok_or(Refused::Unsigned)?;
        let mut credential = None;
        let mut names = None;
        let mut sig = None;
        for part in rest.split(',') {
            match part.trim().split_once('=') {
                Some(("Credential", v)) => credential = Some(v),
                Some(("SignedHeaders", v)) => names = Some(v),
                Some(("Signature", v)) => sig = Some(v),
                _ => {}
            }
        }
        let stamp = req
            .header("x-amz-date")
            .ok_or(Refused::Malformed("no x-amz-date"))?;
        return signer(
            credential.ok_or(Refused::Malformed("no Credential"))?,
            names.ok_or(Refused::Malformed("no SignedHeaders"))?,
            sig.ok_or(Refused::Malformed("no Signature"))?,
            stamp,
            None,
        );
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
    if !names.split(';').any(|n| n == "host") {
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
    req: &Incoming,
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
            .headers
            .iter()
            .filter(|(k, _)| k == name)
            .map(|(_, v)| v.trim())
            .collect();
        if values.is_empty() {
            return Err(Refused::Malformed("a signed header is missing"));
        }
        headers.push((name.to_owned(), values.join(",")));
    }
    let (query, payload) = if signer.presigned {
        let pairs: Vec<_> = req
            .query_pairs()
            .into_iter()
            .filter(|(k, _)| k != "X-Amz-Signature")
            .collect();
        (canonical_query(&pairs), "UNSIGNED-PAYLOAD".to_owned())
    } else {
        let payload = req
            .header("x-amz-content-sha256")
            .ok_or(Refused::Malformed("no x-amz-content-sha256"))?;
        if payload.starts_with("STREAMING-") {
            return Err(Refused::Streaming);
        }
        (canonical_query(&req.query_pairs()), payload.to_owned())
    };
    let request = canonical_request(
        req.method,
        req.path,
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

/// Percent-decoding, leaving malformed escapes as they are.
pub fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(h) = s.get(i + 1..i + 3)
            && let Ok(v) = u8::from_str_radix(h, 16)
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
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
    ) -> Incoming<'a> {
        let rest = url.split_once("://").map_or(url, |(_, r)| r);
        let path_query = &rest[rest.find('/').unwrap()..];
        let (path, query) = path_query.split_once('?').unwrap_or((path_query, ""));
        Incoming {
            method,
            path,
            query,
            headers,
        }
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
        let req = incoming("GET", "/b/o/a%20b?prefix=o%2F&list-type=2", &headers);
        let who = parse(&req).unwrap();
        assert_eq!(who.access_key_id, "AKIAIOSFODNN7EXAMPLE");
        assert!(!who.presigned);
        verify(&req, &who, AWS.secret_access_key, now).unwrap();
        assert_eq!(
            verify(&req, &who, "another secret", now),
            Err(Refused::Mismatch)
        );
        let other = incoming("GET", "/b/o/a%20b?prefix=o%2Fx&list-type=2", &headers);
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
        let req = incoming("GET", "/b/o/a%20b?prefix=o%2F&list-type=2", &ranged);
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
