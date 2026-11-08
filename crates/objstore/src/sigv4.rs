//! AWS Signature Version 4, which R2, S3 and STS all take. Written here
//! rather than taken from `object_store` because a pack's presigned PUT has
//! to sign `If-None-Match: *` (so the URL can never overwrite, §12.3), and
//! `object_store`'s signer signs no headers but `host`.

use ring::{digest, hmac};
use time::OffsetDateTime;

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
    let signature = signature(creds, scope, &date, &stamp, &request);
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
    let (date, stamp) = stamps(now);
    let payload = hex(digest::digest(&digest::SHA256, body).as_ref());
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
    let signature = signature(creds, scope, &date, &stamp, &request);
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

fn signature(creds: &Credentials, scope: &Scope, date: &str, stamp: &str, request: &str) -> String {
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{stamp}\n{date}/{}/{}/aws4_request\n{}",
        scope.region,
        scope.service,
        hex(digest::digest(&digest::SHA256, request.as_bytes()).as_ref())
    );
    let mut key = format!("AWS4{}", creds.secret_access_key).into_bytes();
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
