//! The hostname a connection is for, from its first bytes: a TLS
//! ClientHello's SNI, or a plain HTTP request's `Host`. Nothing here decides
//! anything: what can't be read is passed through as it came.

/// The most read before giving up and passing a connection through.
pub const MAX: usize = 64 << 10;

#[derive(Debug, PartialEq, Eq)]
pub enum Sniffed {
    /// The hostname, lowercase, or none (a ClientHello without SNI).
    Host(Option<String>),
    /// Not what was expected (or too long to read): pass it through.
    Other,
    /// Read more.
    More,
}

/// A TLS ClientHello, which may span records.
pub fn client_hello(buf: &[u8]) -> Sniffed {
    let mut hs = Vec::new();
    let mut at = 0;
    loop {
        let Some(head) = buf.get(at..at + 5) else {
            return if buf.len() >= MAX {
                Sniffed::Other
            } else {
                Sniffed::More
            };
        };
        if head[0] != 22 || head[1] != 3 {
            return Sniffed::Other;
        }
        let len = u16::from_be_bytes([head[3], head[4]]) as usize;
        if len == 0 || len > (1 << 14) + 2048 {
            return Sniffed::Other;
        }
        let Some(body) = buf.get(at + 5..at + 5 + len) else {
            return if buf.len() >= MAX {
                Sniffed::Other
            } else {
                Sniffed::More
            };
        };
        hs.extend_from_slice(body);
        at += 5 + len;
        if hs.len() >= 4 {
            if hs[0] != 1 {
                return Sniffed::Other;
            }
            let need = 4 + (u32::from_be_bytes([0, hs[1], hs[2], hs[3]]) as usize);
            if need > MAX {
                return Sniffed::Other;
            }
            if hs.len() >= need {
                return parse_hello(&hs[4..need]).map_or(Sniffed::Other, Sniffed::Host);
            }
        }
    }
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, b) = (self.0.get(..n)?, self.0.get(n..)?);
        self.0 = b;
        Some(a)
    }
    fn u8(&mut self) -> Option<usize> {
        Some(self.take(1)?[0] as usize)
    }
    fn u16(&mut self) -> Option<usize> {
        let b = self.take(2)?;
        Some(u16::from_be_bytes([b[0], b[1]]) as usize)
    }
}

pub(crate) fn parse_hello(body: &[u8]) -> Option<Option<String>> {
    let mut r = Reader(body);
    r.take(2 + 32)?;
    let n = r.u8()?;
    r.take(n)?;
    let n = r.u16()?;
    r.take(n)?;
    let n = r.u8()?;
    r.take(n)?;
    if r.0.is_empty() {
        return Some(None);
    }
    let n = r.u16()?;
    let mut ext = Reader(r.take(n)?);
    while !ext.0.is_empty() {
        let ty = ext.u16()?;
        let n = ext.u16()?;
        let data = ext.take(n)?;
        if ty != 0 {
            continue;
        }
        let mut list = Reader(data);
        let n = list.u16()?;
        let mut names = Reader(list.take(n)?);
        while !names.0.is_empty() {
            let kind = names.u8()?;
            let n = names.u16()?;
            let name = names.take(n)?;
            if kind == 0 {
                return Some(host(name));
            }
        }
    }
    Some(None)
}

/// A hostname as sent, lowercased, if it is one.
fn host(name: &[u8]) -> Option<String> {
    let s = std::str::from_utf8(name).ok()?;
    let s = s.trim_end_matches('.').to_ascii_lowercase();
    (!s.is_empty()
        && s.len() <= 253
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.' || b == b'_'))
    .then_some(s)
}

/// A plain HTTP/1 request's head: its `Host`, without the port.
pub fn http_host(buf: &[u8]) -> Sniffed {
    let limit = buf.len().min(16 << 10);
    let Some(end) = buf[..limit].windows(4).position(|w| w == b"\r\n\r\n") else {
        // So far a method, then (once there's more) a space.
        let word = buf.iter().take_while(|b| b.is_ascii_uppercase()).count();
        let so_far = word <= 16 && (word == buf.len() || (word > 0 && buf[word] == b' '));
        return if so_far && buf.len() < 16 << 10 {
            Sniffed::More
        } else {
            Sniffed::Other
        };
    };
    let Ok(head) = std::str::from_utf8(&buf[..end]) else {
        return Sniffed::Other;
    };
    let mut lines = head.split("\r\n");
    let request = lines.next().unwrap_or("");
    let mut parts = request.split(' ');
    let (Some(method), Some(_), Some(version)) = (parts.next(), parts.next(), parts.next()) else {
        return Sniffed::Other;
    };
    if method.is_empty()
        || !method.bytes().all(|b| b.is_ascii_uppercase())
        || !version.starts_with("HTTP/1.")
    {
        return Sniffed::Other;
    }
    for line in lines {
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("host")
        {
            let v = v.trim();
            let v = match v.rsplit_once(':') {
                Some((h, port)) if port.bytes().all(|b| b.is_ascii_digit()) => h,
                _ => v,
            };
            return Sniffed::Host(host(v.as_bytes()));
        }
    }
    Sniffed::Host(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A ClientHello naming `sni`, in records of at most `split` bytes.
    fn hello(sni: Option<&str>, split: usize) -> Vec<u8> {
        let mut body = vec![3, 3];
        body.extend([7u8; 32]);
        body.push(32);
        body.extend([1u8; 32]);
        body.extend([0, 4, 0x13, 0x01, 0x13, 0x02]);
        body.extend([1, 0]);
        let mut exts = Vec::new();
        // A GREASE-like extension first.
        exts.extend([0x0a, 0x0a, 0, 1, 0]);
        if let Some(sni) = sni {
            let name = sni.as_bytes();
            let mut list = vec![0];
            list.extend((name.len() as u16).to_be_bytes());
            list.extend(name);
            let mut data = (list.len() as u16).to_be_bytes().to_vec();
            data.extend(list);
            exts.extend([0, 0]);
            exts.extend((data.len() as u16).to_be_bytes());
            exts.extend(data);
        }
        exts.extend([0xfe, 0x0d, 0, 2, 9, 9]);
        body.extend((exts.len() as u16).to_be_bytes());
        body.extend(exts);
        let mut hs = vec![1];
        hs.extend(&(body.len() as u32).to_be_bytes()[1..]);
        hs.extend(body);
        let mut out = Vec::new();
        for chunk in hs.chunks(split) {
            out.extend([22, 3, 1]);
            out.extend((chunk.len() as u16).to_be_bytes());
            out.extend(chunk);
        }
        out
    }

    #[test]
    fn sni_from_a_client_hello() {
        let h = hello(Some("Registry.NPMJS.org."), 1000);
        assert_eq!(
            client_hello(&h),
            Sniffed::Host(Some("registry.npmjs.org".into()))
        );
        for cut in [0, 3, 5, 40, h.len() - 1] {
            assert_eq!(client_hello(&h[..cut]), Sniffed::More, "cut at {cut}");
        }
        // Over several records.
        let h = hello(Some("pypi.org"), 17);
        assert_eq!(client_hello(&h), Sniffed::Host(Some("pypi.org".into())));
        assert_eq!(client_hello(&h[..h.len() - 3]), Sniffed::More);
        assert_eq!(client_hello(&hello(None, 1000)), Sniffed::Host(None));
    }

    #[test]
    fn what_isnt_a_client_hello_passes() {
        assert_eq!(client_hello(b"SSH-2.0-OpenSSH_9.6\r\n"), Sniffed::Other);
        assert_eq!(client_hello(b"GET / HTTP/1.1\r\n"), Sniffed::Other);
        // An application-data record.
        assert_eq!(client_hello(&[23, 3, 3, 0, 1, 0]), Sniffed::Other);
        // Truncated inside: the lengths don't add up.
        let mut h = hello(Some("pypi.org"), 1000);
        h[43] = 0xff;
        assert_eq!(client_hello(&h), Sniffed::Other);
        assert_eq!(client_hello(&vec![22; MAX]), Sniffed::Other);
    }

    #[test]
    fn host_from_an_http_request() {
        let req = b"GET /lodash HTTP/1.1\r\nUser-Agent: npm\r\nHOST: Registry.npmjs.org:80\r\n\r\n";
        assert_eq!(
            http_host(req),
            Sniffed::Host(Some("registry.npmjs.org".into()))
        );
        assert_eq!(http_host(&req[..20]), Sniffed::More);
        assert_eq!(http_host(b"GE"), Sniffed::More);
        assert_eq!(http_host(b"GET / HTTP/1.0\r\n\r\n"), Sniffed::Host(None));
        assert_eq!(http_host(b"\x16\x03\x01\x02\x00"), Sniffed::Other);
        assert_eq!(http_host(b"hello there\r\n\r\n"), Sniffed::Other);
    }
}
