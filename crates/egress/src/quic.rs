//! QUIC's handshake, for the hostname it's for. A client's Initial packets
//! are encrypted with keys anyone can derive from the packet itself (RFC
//! 9001 §5.2), so the ClientHello they carry, and its SNI, can be read
//! without secrets. The host agent's rules queue only machines' long-header
//! UDP 443 datagrams here (the handshake's); the connection's data after it
//! is short-header and never leaves the kernel.
//!
//! A flow's Initials are held until its whole ClientHello is in, then passed
//! or dropped together, so a server never has part of a ClientHello this
//! hasn't read. The registries' hostnames and Encrypted Client Hello are
//! dropped, and the client falls back to TCP, where the proxy checks it. So
//! is whatever can't be read: other versions, Initials that don't decrypt,
//! CRYPTO data that contradicts itself.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::time::{Duration, Instant};

use rustls::Side;
use rustls::quic::{Keys, Version};

const V1: u32 = 1;
const V2: u32 = 0x6b33_43cf;
/// The longest ClientHello read; a longer one is dropped.
const MAX_HELLO: usize = 16 << 10;
/// Initials held for one flow while the rest of its ClientHello comes.
const MAX_HELD: usize = 16;
/// How long a ClientHello's packets are held for the rest of it.
pub const HOLD: Duration = Duration::from_secs(2);
/// A flow is forgotten this long after its last Initial: longer than a
/// server waits for a handshake to finish.
const IDLE: Duration = Duration::from_secs(300);
/// Flows one machine may have at once. Past it, its new ones are dropped
/// (and fall back to TCP): it can't make this forget a flow early.
const PER_MACHINE: usize = 4096;

/// Whether a QUIC connection for `host` may go out: not to the registries,
/// which TCP gets checked for, nor hidden behind Encrypted Client Hello.
pub fn allowed(host: Option<&str>) -> bool {
    host.is_none_or(|h| crate::registry(h).is_none() && !crate::ECH_PUBLIC_NAMES.contains(&h))
}

/// A ClientHello read whole.
#[derive(Debug, PartialEq, Eq)]
pub struct Hello {
    pub host: Option<String>,
    pub allowed: bool,
}

/// What to do now: each datagram that's decided (this one, or those held
/// for its flow) and whether it passes; and the flow's ClientHello, the
/// first time it's whole.
#[derive(Debug)]
pub struct Decision<T> {
    pub verdicts: Vec<(T, bool)>,
    pub hello: Option<Hello>,
}

impl<T> Decision<T> {
    fn one(item: T, pass: bool) -> Self {
        Decision {
            verdicts: vec![(item, pass)],
            hello: None,
        }
    }
}

type Tuple = (SocketAddrV4, SocketAddrV4);
/// A flow: the client, the server, and the client's first destination
/// connection ID, which its Initial keys come from.
type FlowKey = (SocketAddrV4, SocketAddrV4, Vec<u8>);

struct Flow<T> {
    keys: Keys,
    crypto: Crypto,
    /// Once decided: whether its Initials pass.
    verdict: Option<bool>,
    held: Vec<(Instant, T)>,
    seen: Instant,
}

/// The flows being handshaken, over every machine.
pub struct Inspector<T> {
    flows: HashMap<FlowKey, Flow<T>>,
    /// Each client and server's latest flow: a client's later Initials carry
    /// the server's connection ID, with the first one's keys.
    tuples: HashMap<Tuple, Vec<u8>>,
    per_machine: HashMap<Ipv4Addr, usize>,
}

impl<T> Default for Inspector<T> {
    fn default() -> Self {
        Inspector {
            flows: HashMap::new(),
            tuples: HashMap::new(),
            per_machine: HashMap::new(),
        }
    }
}

impl<T> Inspector<T> {
    /// A datagram from `src` to `dst` (UDP's payload), and what stands for it
    /// until it's decided.
    pub fn datagram(
        &mut self,
        now: Instant,
        src: SocketAddrV4,
        dst: SocketAddrV4,
        d: &[u8],
        item: T,
    ) -> Decision<T> {
        let Some(packets) = long_packets(d) else {
            return Decision::one(item, false);
        };
        let mut flow: Option<FlowKey> = None;
        let mut frames = Vec::new();
        for p in packets.iter().filter(|p| p.initial) {
            let Some((key, payload)) = self.open(now, src, dst, d, p) else {
                return Decision::one(item, false);
            };
            if flow.as_ref().is_some_and(|f| *f != key) {
                return Decision::one(item, false);
            }
            flow = Some(key);
            let Some(mut f) = crypto_frames(&payload) else {
                return Decision::one(item, false);
            };
            frames.append(&mut f);
        }
        let Some(key) = flow else {
            // 0-RTT or Handshake packets: nothing to read, and nothing a
            // server takes without the Initial this has seen.
            return Decision::one(item, true);
        };
        self.tuples.insert((src, dst), key.2.clone());
        let f = self.flows.get_mut(&key).expect("opened");
        f.seen = now;
        if let Some(v) = f.verdict {
            return Decision::one(item, v);
        }
        let mut whole = None;
        for (off, data) in &frames {
            if !f.crypto.add(*off, data) {
                whole = Some(None);
                break;
            }
        }
        let whole = whole.or_else(|| f.crypto.hello());
        let Some(host) = whole else {
            if f.held.len() >= MAX_HELD {
                return decide(f, item, None);
            }
            f.held.push((now, item));
            return Decision {
                verdicts: Vec::new(),
                hello: None,
            };
        };
        decide(f, item, host)
    }

    /// The datagrams held too long, to drop; and flows forgotten.
    pub fn expire(&mut self, now: Instant) -> Vec<T> {
        let mut out = Vec::new();
        for f in self.flows.values_mut() {
            if f.held
                .first()
                .is_some_and(|(at, _)| now.duration_since(*at) >= HOLD)
            {
                out.extend(f.held.drain(..).map(|(_, t)| t));
            }
        }
        let gone: Vec<FlowKey> = self
            .flows
            .iter()
            .filter(|(_, f)| f.held.is_empty() && now.duration_since(f.seen) >= IDLE)
            .map(|(k, _)| k.clone())
            .collect();
        for k in gone {
            self.flows.remove(&k);
            if let Some(n) = self.per_machine.get_mut(k.0.ip()) {
                *n -= 1;
                if *n == 0 {
                    self.per_machine.remove(k.0.ip());
                }
            }
            if self.tuples.get(&(k.0, k.1)) == Some(&k.2) {
                self.tuples.remove(&(k.0, k.1));
            }
        }
        out
    }

    /// An Initial decrypted, and the flow it's for (made if it's new).
    fn open(
        &mut self,
        now: Instant,
        src: SocketAddrV4,
        dst: SocketAddrV4,
        d: &[u8],
        p: &Packet,
    ) -> Option<(FlowKey, Vec<u8>)> {
        let dcid = d[p.dcid.clone()].to_vec();
        let key = (src, dst, dcid.clone());
        if let Some(f) = self.flows.get(&key)
            && let Some(payload) = decrypt(&f.keys, d, p)
        {
            return Some((key, payload));
        }
        if let Some(first) = self.tuples.get(&(src, dst)).filter(|c| **c != dcid) {
            let k = (src, dst, first.clone());
            if let Some(f) = self.flows.get(&k)
                && let Some(payload) = decrypt(&f.keys, d, p)
            {
                return Some((k, payload));
            }
        }
        if self.flows.contains_key(&key) {
            return None;
        }
        let keys = initial_keys(p.version, &dcid);
        let payload = decrypt(&keys, d, p)?;
        let n = self.per_machine.entry(*src.ip()).or_default();
        if *n >= PER_MACHINE {
            return None;
        }
        *n += 1;
        self.flows.insert(
            key.clone(),
            Flow {
                keys,
                crypto: Crypto::default(),
                verdict: None,
                held: Vec::new(),
                seen: now,
            },
        );
        Some((key, payload))
    }
}

/// The flow's verdict, from its ClientHello (`None`: unreadable), for this
/// datagram and those held.
fn decide<T>(f: &mut Flow<T>, item: T, host: Option<Option<String>>) -> Decision<T> {
    let hello = host.map(|host| Hello {
        allowed: allowed(host.as_deref()),
        host,
    });
    let pass = hello.as_ref().is_some_and(|h| h.allowed);
    f.verdict = Some(pass);
    f.crypto = Crypto::default();
    let mut verdicts: Vec<(T, bool)> = f.held.drain(..).map(|(_, t)| (t, pass)).collect();
    verdicts.push((item, pass));
    Decision { verdicts, hello }
}

fn initial_keys(version: Version, dcid: &[u8]) -> Keys {
    let rustls::SupportedCipherSuite::Tls13(suite) =
        rustls::crypto::aws_lc_rs::cipher_suite::TLS13_AES_128_GCM_SHA256
    else {
        unreachable!("a TLS 1.3 suite")
    };
    Keys::initial(
        version,
        suite,
        suite.quic.expect("QUIC keys"),
        dcid,
        Side::Server,
    )
}

/// A long-header packet in a datagram.
struct Packet {
    version: Version,
    initial: bool,
    start: usize,
    dcid: std::ops::Range<usize>,
    /// Where its packet number starts, and where it ends.
    pn: usize,
    end: usize,
}

/// The datagram's long-header packets (QUIC may coalesce several), or `None`
/// for one this won't pass: another version, or not well-formed. A short
/// header ends them: it's the rest of the datagram.
fn long_packets(d: &[u8]) -> Option<Vec<Packet>> {
    let mut out = Vec::new();
    let mut at = 0;
    let mut dcid: Option<&[u8]> = None;
    while at < d.len() && d[at] & 0x80 != 0 {
        let first = d[at];
        if first & 0x40 == 0 {
            return None;
        }
        let mut r = Cursor { d, at: at + 1 };
        let version = match u32::from_be_bytes(r.take(4)?.try_into().ok()?) {
            V1 => Version::V1,
            V2 => Version::V2,
            _ => return None,
        };
        let ty = (first >> 4) & 3;
        let (initial, retry) = match version {
            Version::V2 => (ty == 1, ty == 0),
            _ => (ty == 0, ty == 3),
        };
        if retry {
            return None;
        }
        let n = r.byte()? as usize;
        if n > 20 {
            return None;
        }
        let start = r.at;
        let id = r.take(n)?;
        // Coalesced packets are for one connection.
        if dcid.is_some_and(|c| c != id) {
            return None;
        }
        dcid = Some(id);
        let n = r.byte()? as usize;
        if n > 20 {
            return None;
        }
        r.take(n)?;
        if initial {
            let n = usize::try_from(r.varint()?).ok()?;
            r.take(n)?;
        }
        let len = usize::try_from(r.varint()?).ok()?;
        let pn = r.at;
        let end = pn.checked_add(len).filter(|e| *e <= d.len())?;
        out.push(Packet {
            version,
            initial,
            start: at,
            dcid: start..start + id.len(),
            pn,
            end,
        });
        at = end;
    }
    Some(out)
}

/// An Initial's payload, decrypted with `keys`.
fn decrypt(keys: &Keys, d: &[u8], p: &Packet) -> Option<Vec<u8>> {
    let mut pkt = d[p.start..p.end].to_vec();
    let pn = p.pn - p.start;
    let sample = pkt
        .get(pn + 4..pn + 4 + keys.remote.header.sample_len())?
        .to_vec();
    let (first, rest) = pkt.split_first_mut()?;
    keys.remote
        .header
        .decrypt_in_place(&sample, first, rest.get_mut(pn - 1..pn + 3)?)
        .ok()?;
    let pn_len = (pkt[0] & 3) as usize + 1;
    let number = pkt[pn..pn + pn_len]
        .iter()
        .fold(0u64, |n, b| (n << 8) | u64::from(*b));
    let (header, payload) = pkt.split_at_mut(pn + pn_len);
    let plain = keys
        .remote
        .packet
        .decrypt_in_place(number, header, payload)
        .ok()?;
    Some(plain.to_vec())
}

/// The CRYPTO frames in an Initial's payload, or `None` if it has a frame an
/// Initial can't.
fn crypto_frames(payload: &[u8]) -> Option<Vec<(u64, Vec<u8>)>> {
    let mut r = Cursor { d: payload, at: 0 };
    let mut out = Vec::new();
    while r.at < payload.len() {
        match r.varint()? {
            0x00 | 0x01 => {}
            ty @ (0x02 | 0x03) => {
                r.varint()?;
                r.varint()?;
                let ranges = r.varint()?;
                r.varint()?;
                for _ in 0..ranges {
                    r.varint()?;
                    r.varint()?;
                }
                if ty == 0x03 {
                    for _ in 0..3 {
                        r.varint()?;
                    }
                }
            }
            0x06 => {
                let off = r.varint()?;
                let n = usize::try_from(r.varint()?).ok()?;
                out.push((off, r.take(n)?.to_vec()));
            }
            0x1c => {
                r.varint()?;
                r.varint()?;
                let n = usize::try_from(r.varint()?).ok()?;
                r.take(n)?;
            }
            _ => return None,
        }
    }
    Some(out)
}

/// The CRYPTO stream so far.
#[derive(Default)]
struct Crypto {
    buf: Vec<u8>,
    got: Vec<bool>,
}

impl Crypto {
    /// `false` if it's past [`MAX_HELLO`] or contradicts what came before.
    fn add(&mut self, off: u64, data: &[u8]) -> bool {
        let Some(end) = usize::try_from(off)
            .ok()
            .and_then(|o| o.checked_add(data.len()))
            .filter(|e| *e <= MAX_HELLO)
        else {
            return false;
        };
        let off = end - data.len();
        if self.buf.len() < end {
            self.buf.resize(end, 0);
            self.got.resize(end, false);
        }
        for (i, b) in data.iter().enumerate() {
            let at = off + i;
            if self.got[at] && self.buf[at] != *b {
                return false;
            }
            self.buf[at] = *b;
            self.got[at] = true;
        }
        true
    }

    /// Once it's in whole: the ClientHello's SNI, or `Some(None)` if it isn't
    /// one.
    fn hello(&self) -> Option<Option<Option<String>>> {
        if self.got.len() < 4 || !self.got[..4].iter().all(|g| *g) {
            return None;
        }
        if self.buf[0] != 1 {
            return Some(None);
        }
        let need = 4 + u32::from_be_bytes([0, self.buf[1], self.buf[2], self.buf[3]]) as usize;
        if need > MAX_HELLO {
            return Some(None);
        }
        if self.got.len() < need || !self.got[..need].iter().all(|g| *g) {
            return None;
        }
        Some(crate::sniff::parse_hello(&self.buf[4..need]))
    }
}

struct Cursor<'a> {
    d: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.d.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(s)
    }
    fn byte(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    fn varint(&mut self) -> Option<u64> {
        let first = self.byte()?;
        let n = 1usize << (first >> 6);
        let mut v = u64::from(first & 0x3f);
        for b in self.take(n - 1)? {
            v = (v << 8) | u64::from(*b);
        }
        Some(v)
    }
}

/// Client Initials for tests: a real ClientHello for `host` (rustls's), cut
/// into CRYPTO frames of at most `split` bytes, one Initial each.
#[doc(hidden)]
pub mod testing {
    use std::sync::Arc;

    use rustls::Side;
    use rustls::quic::Keys;
    pub use rustls::quic::Version;

    pub fn client_hello(host: &str) -> Vec<u8> {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let mut config = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .expect("TLS 1.3")
            .with_root_certificates(rustls::RootCertStore::empty())
            .with_no_client_auth();
        config.alpn_protocols = vec![b"h3".to_vec()];
        let mut conn = rustls::quic::ClientConnection::new(
            Arc::new(config),
            Version::V1,
            host.to_owned().try_into().expect("a hostname"),
            vec![0x04, 0x01, 0x00],
        )
        .expect("a client");
        let mut hello = Vec::new();
        let _ = conn.write_hs(&mut hello);
        hello
    }

    /// `crypto` as Initials sent to `dcid`, keyed by `keys_from` (the first
    /// destination ID), each padded to 1200 bytes.
    pub fn initials(
        version: Version,
        dcid: &[u8],
        keys_from: &[u8],
        crypto: &[u8],
        split: usize,
    ) -> Vec<Vec<u8>> {
        let rustls::SupportedCipherSuite::Tls13(suite) =
            rustls::crypto::aws_lc_rs::cipher_suite::TLS13_AES_128_GCM_SHA256
        else {
            unreachable!()
        };
        let keys = Keys::initial(version, suite, suite.quic.unwrap(), keys_from, Side::Client);
        crypto
            .chunks(split)
            .enumerate()
            .map(|(i, chunk)| {
                let off = i * split;
                let mut frames = vec![0x06];
                varint(&mut frames, off as u64);
                varint(&mut frames, chunk.len() as u64);
                frames.extend_from_slice(chunk);
                packet(&keys, version, dcid, i as u32, frames)
            })
            .collect()
    }

    pub fn packet(
        keys: &Keys,
        version: Version,
        dcid: &[u8],
        number: u32,
        mut frames: Vec<u8>,
    ) -> Vec<u8> {
        let ty = if matches!(version, Version::V2) { 1 } else { 0 };
        let v: u32 = if matches!(version, Version::V2) {
            super::V2
        } else {
            super::V1
        };
        let mut h = vec![0xc3 | (ty << 4)];
        h.extend_from_slice(&v.to_be_bytes());
        h.push(dcid.len() as u8);
        h.extend_from_slice(dcid);
        h.push(0);
        h.push(0);
        let len = 1200usize
            .saturating_sub(h.len() + 2 + 4 + 16)
            .max(frames.len());
        frames.resize(len, 0);
        varint2(&mut h, (4 + frames.len() + 16) as u64);
        let pn_at = h.len();
        h.extend_from_slice(&number.to_be_bytes());
        let tag = keys
            .local
            .packet
            .encrypt_in_place(u64::from(number), &h, &mut frames)
            .unwrap();
        frames.extend_from_slice(tag.as_ref());
        let sample = frames[..16].to_vec();
        let (first, rest) = h.split_at_mut(1);
        keys.local
            .header
            .encrypt_in_place(&sample, &mut first[0], &mut rest[pn_at - 1..])
            .unwrap();
        h.extend_from_slice(&frames);
        h
    }

    fn varint(out: &mut Vec<u8>, v: u64) {
        if v < 64 {
            out.push(v as u8);
        } else {
            varint2(out, v);
        }
    }

    fn varint2(out: &mut Vec<u8>, v: u64) {
        out.extend_from_slice(&(0x4000 | v as u16).to_be_bytes());
    }
}

#[cfg(test)]
mod tests;
