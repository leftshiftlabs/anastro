//! Scrubbing secret values out of what a machine prints (§19.6): every
//! resolved value, and its base64 and URL-encoded forms, becomes
//! `[secret:NAME]` before output leaves the host agent, so it never reaches
//! the model, Pi's log or the UI. Each line of a multi-line value (an `.env`
//! file) counts on its own too.

use std::sync::{Arc, RwLock};

/// Shorter values (and lines) aren't scrubbed: they'd blank out ordinary
/// output.
const MIN_LEN: usize = 6;

/// What to look for, longest first so a value's encoded form wins over a
/// shorter value inside it.
#[derive(Debug, Default)]
pub struct Patterns {
    list: Vec<(Vec<u8>, Vec<u8>)>,
    longest: usize,
}

impl Patterns {
    pub fn add(&mut self, name: &str, value: &str) {
        let replacement = format!("[secret:{name}]").into_bytes();
        let mut forms: Vec<Vec<u8>> = Vec::new();
        let mut push = |v: &[u8]| {
            if v.len() >= MIN_LEN && !forms.iter().any(|f| f == v) {
                forms.push(v.to_vec());
            }
        };
        let mut candidates = vec![value.to_owned()];
        if value.contains('\n') {
            candidates.extend(value.lines().map(|l| l.trim().to_owned()));
        }
        for v in &candidates {
            let b = v.as_bytes();
            push(b);
            for e in [
                &data_encoding::BASE64,
                &data_encoding::BASE64_NOPAD,
                &data_encoding::BASE64URL,
                &data_encoding::BASE64URL_NOPAD,
            ] {
                push(e.encode(b).as_bytes());
            }
            push(percent_encode(b).as_bytes());
        }
        for f in forms {
            if !self.list.iter().any(|(p, _)| *p == f) {
                self.longest = self.longest.max(f.len());
                self.list.push((f, replacement.clone()));
            }
        }
        self.list.sort_by_key(|(p, _)| std::cmp::Reverse(p.len()));
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// The earliest match at or after `from`: where, how long, and its
    /// replacement.
    fn find(&self, hay: &[u8], from: usize) -> Option<(usize, usize, &[u8])> {
        let mut best: Option<(usize, usize, &[u8])> = None;
        for (p, r) in &self.list {
            if let Some(i) = find(&hay[from..], p) {
                let at = from + i;
                if best.is_none_or(|(b, len, _)| at < b || (at == b && p.len() > len)) {
                    best = Some((at, p.len(), r));
                }
            }
        }
        best
    }

    /// Scrub a whole buffer.
    pub fn scrub(&self, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len());
        let mut i = 0;
        while let Some((at, len, r)) = self.find(data, i) {
            out.extend_from_slice(&data[i..at]);
            out.extend_from_slice(r);
            i = at + len;
        }
        out.extend_from_slice(&data[i..]);
        out
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// `application/x-www-form-urlencoded`-style percent encoding of everything
/// but unreserved characters, the form values take in URLs.
fn percent_encode(b: &[u8]) -> String {
    let mut s = String::new();
    for &c in b {
        if c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b'~') {
            s.push(c as char);
        } else {
            s.push_str(&format!("%{c:02X}"));
        }
    }
    s
}

/// A machine's scrub set, shared by its streams: a value saved mid-command
/// is scrubbed from then on (§19.7).
pub type Shared = Arc<RwLock<Patterns>>;

/// One output stream (stdout, stderr), holding back what could be the start
/// of a value split across chunks until the next chunk or the end.
pub struct Stream {
    patterns: Shared,
    pending: Vec<u8>,
}

impl Stream {
    pub fn new(patterns: Shared) -> Self {
        Self {
            patterns,
            pending: Vec::new(),
        }
    }

    pub fn push(&mut self, data: &str) -> String {
        let p = self.patterns.read().expect("patterns");
        if p.is_empty() && self.pending.is_empty() {
            return data.to_owned();
        }
        self.pending.extend_from_slice(data.as_bytes());
        let mut out = Vec::new();
        let mut i = 0;
        while let Some((at, len, r)) = p.find(&self.pending, i) {
            out.extend_from_slice(&self.pending[i..at]);
            out.extend_from_slice(r);
            i = at + len;
        }
        let rest = self.pending.len() - i;
        let keep = rest.min(p.longest.saturating_sub(1));
        let mut cut = self.pending.len() - keep;
        // Whole characters only: the output is text.
        while cut > i && cut < self.pending.len() && (self.pending[cut] & 0xC0) == 0x80 {
            cut -= 1;
        }
        out.extend_from_slice(&self.pending[i..cut]);
        self.pending.drain(..cut);
        String::from_utf8_lossy(&out).into_owned()
    }

    /// Bytes pushed but held back, not yet passed on.
    pub fn held(&self) -> usize {
        self.pending.len()
    }

    /// The rest, at the end of the stream.
    pub fn finish(&mut self) -> String {
        let p = self.patterns.read().expect("patterns");
        let out = p.scrub(&self.pending);
        self.pending.clear();
        String::from_utf8_lossy(&out).into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared(values: &[(&str, &str)]) -> Shared {
        let mut p = Patterns::default();
        for (n, v) in values {
            p.add(n, v);
        }
        Arc::new(RwLock::new(p))
    }

    #[test]
    fn values_and_their_encodings() {
        let p = shared(&[("STRIPE_KEY", "sk_test_51Hx+/=abc")]);
        let p = p.read().unwrap();
        let b64 = data_encoding::BASE64.encode(b"sk_test_51Hx+/=abc");
        let text = format!("key=sk_test_51Hx+/=abc b64={b64} url=sk_test_51Hx%2B%2F%3Dabc ok");
        assert_eq!(
            String::from_utf8(p.scrub(text.as_bytes())).unwrap(),
            "key=[secret:STRIPE_KEY] b64=[secret:STRIPE_KEY] url=[secret:STRIPE_KEY] ok"
        );
    }

    #[test]
    fn lines_of_files_and_short_values() {
        let p = shared(&[
            (
                "app-env",
                "DATABASE_URL=postgres://app:hunter2@db/app\nX=1\n",
            ),
            ("PIN", "1234"),
        ]);
        let p = p.read().unwrap();
        let out = p.scrub(b"DATABASE_URL=postgres://app:hunter2@db/app X=1 1234");
        assert_eq!(String::from_utf8(out).unwrap(), "[secret:app-env] X=1 1234");
    }

    #[test]
    fn values_split_across_chunks() {
        let p = shared(&[("K", "supersecretvalue")]);
        let mut s = Stream::new(p.clone());
        let mut out = s.push("before super");
        out += &s.push("secret");
        out += &s.push("value after é");
        out += &s.finish();
        assert_eq!(out, "before [secret:K] after é");
        // Added mid-stream: scrubbed from then on.
        p.write().unwrap().add("NEW", "rk_live_0987");
        let mut s2 = Stream::new(p);
        assert_eq!(
            s2.push("x rk_live_0987 y") + &s2.finish(),
            "x [secret:NEW] y"
        );
    }

    #[test]
    fn nothing_to_scrub_passes_through() {
        let mut s = Stream::new(Shared::default());
        assert_eq!(s.push("hello"), "hello");
        assert_eq!(s.finish(), "");
    }
}
