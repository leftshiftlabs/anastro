use std::time::{Duration, Instant};

use rustls::quic::Version;

use super::testing::{client_hello, initials};
use super::*;

fn hex(s: &str) -> Vec<u8> {
    let s: String = s.split_whitespace().collect();
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn client() -> SocketAddrV4 {
    "10.213.0.2:50000".parse().unwrap()
}

fn server() -> SocketAddrV4 {
    "198.51.100.2:443".parse().unwrap()
}

const X: &[u8] = &[1, 2, 3, 4, 5, 6, 7, 8];
const Y: &[u8] = &[9, 9, 9, 9, 9, 9, 9, 9];

fn hello(host: &str) -> Option<Hello> {
    Some(Hello {
        host: Some(host.to_owned()),
        allowed: allowed(Some(host)),
    })
}

#[test]
fn the_rfcs_client_initials() {
    for (version, f) in [
        ("v1", include_str!("rfc9001-client-initial.hex")),
        ("v2", include_str!("rfc9369-client-initial.hex")),
    ] {
        let mut i = Inspector::default();
        let d = i.datagram(Instant::now(), client(), server(), &hex(f), 1);
        assert_eq!(d.verdicts, [(1, true)], "{version}");
        assert_eq!(d.hello, hello("example.com"), "{version}");
    }
}

#[test]
fn a_clienthello_over_several_initials_is_held_until_its_whole() {
    let now = Instant::now();
    for (host, pass) in [("example.org", true), ("registry.npmjs.org", false)] {
        for version in [Version::V1, Version::V2] {
            // In five pieces: past one Initial, within what's held.
            let ch = client_hello(host);
            let ps = initials(version, X, X, &ch, ch.len().div_ceil(5));
            assert!(ps.len() >= 3, "{}", ps.len());
            let mut i = Inspector::default();
            // Out of order, as datagrams may come.
            let last = ps.len() - 1;
            for n in (1..=last).rev() {
                let d = i.datagram(now, client(), server(), &ps[n], n);
                assert!(d.verdicts.is_empty() && d.hello.is_none(), "{host}: held");
            }
            let d = i.datagram(now, client(), server(), &ps[0], 0);
            let mut want: Vec<(usize, bool)> = (1..=last).rev().map(|n| (n, pass)).collect();
            want.push((0, pass));
            assert_eq!(d.verdicts, want, "{host}");
            assert_eq!(d.hello, hello(host));
            // A retransmission: as decided, without reading it again.
            let d = i.datagram(now, client(), server(), &ps[1], 9);
            assert_eq!(d.verdicts, [(9, pass)]);
            assert_eq!(d.hello, None);
        }
    }
}

#[test]
fn the_hidden_and_the_unnamed() {
    let mut i = Inspector::default();
    let ps = initials(Version::V1, X, X, &client_hello("cloudflare-ech.com"), 2000);
    let d = i.datagram(Instant::now(), client(), server(), &ps[0], 0);
    assert_eq!(d.verdicts, [(0, false)]);
    // An address, not a name: no SNI, which TCP passes too.
    let ps = initials(Version::V1, Y, Y, &client_hello("198.51.100.2"), 2000);
    let d = i.datagram(Instant::now(), client(), server(), &ps[0], 1);
    assert_eq!(d.verdicts, [(1, true)]);
    assert_eq!(
        d.hello,
        Some(Hello {
            host: None,
            allowed: true
        })
    );
}

#[test]
fn later_initials_to_the_servers_id_use_the_first_ones_keys() {
    let now = Instant::now();
    let ch = client_hello("registry.npmjs.org");
    let first = initials(Version::V1, X, X, &ch[..100], 100);
    // The rest, sent once the server named its own ID.
    let rest: Vec<Vec<u8>> = initials(Version::V1, Y, X, &ch, 100)
        .into_iter()
        .skip(1)
        .collect();
    let mut i = Inspector::default();
    assert!(
        i.datagram(now, client(), server(), &first[0], 0)
            .verdicts
            .is_empty()
    );
    let mut d = None;
    for (n, p) in rest.iter().enumerate() {
        d = Some(i.datagram(now, client(), server(), p, n + 1));
    }
    let d = d.unwrap();
    assert!(d.verdicts.iter().all(|(_, pass)| !pass));
    assert_eq!(d.verdicts.len(), rest.len() + 1);
    assert_eq!(d.hello, hello("registry.npmjs.org"));

    // From another port, it's no flow this knows: dropped.
    let mut i = Inspector::default();
    assert!(
        i.datagram(now, client(), server(), &first[0], 0)
            .verdicts
            .is_empty()
    );
    let moved: SocketAddrV4 = "10.213.0.2:50001".parse().unwrap();
    let d = i.datagram(now, moved, server(), &rest[0], 1);
    assert_eq!(d.verdicts, [(1, false)]);
    assert_eq!(i.expire(now + HOLD), [0]);
}

#[test]
fn what_cant_be_read_is_dropped() {
    let now = Instant::now();
    let mut i = Inspector::default();
    let p = initials(Version::V1, X, X, &client_hello("example.org"), 2000).remove(0);

    let mut other = p.clone();
    other[1..5].copy_from_slice(&0xff00_001du32.to_be_bytes());
    assert_eq!(
        i.datagram(now, client(), server(), &other, 0).verdicts,
        [(0, false)],
        "another version"
    );
    let mut bad = p.clone();
    let n = bad.len();
    bad[n - 1] ^= 1;
    assert_eq!(
        i.datagram(now, client(), server(), &bad, 1).verdicts,
        [(1, false)],
        "doesn't decrypt"
    );
    assert_eq!(
        i.datagram(now, client(), server(), &p[..p.len() - 1], 2)
            .verdicts,
        [(2, false)],
        "cut short"
    );
    let mut two = p.clone();
    two.extend_from_slice(&initials(Version::V1, Y, Y, &client_hello("example.org"), 2000)[0]);
    assert_eq!(
        i.datagram(now, client(), server(), &two, 3).verdicts,
        [(3, false)],
        "coalesced for two connections"
    );

    // CRYPTO data that contradicts itself: the flow's dropped for good.
    let ch = client_hello("example.org");
    let mut changed = ch.clone();
    changed[50] ^= 1;
    let a = initials(Version::V1, X, X, &ch, 100);
    let b = initials(Version::V1, X, X, &changed, 100);
    let mut i = Inspector::default();
    assert!(
        i.datagram(now, client(), server(), &a[0], 0)
            .verdicts
            .is_empty()
    );
    let d = i.datagram(now, client(), server(), &b[0], 1);
    assert_eq!(d.verdicts, [(0, false), (1, false)]);
    for (n, p) in a.iter().enumerate().skip(1) {
        assert_eq!(
            i.datagram(now, client(), server(), p, n).verdicts,
            [(n, false)]
        );
    }
}

#[test]
fn whats_not_an_initial_passes() {
    let mut i = Inspector::default();
    let now = Instant::now();
    // A short header: the connection's data.
    assert_eq!(
        i.datagram(now, client(), server(), &[0x40, 1, 2, 3], 0)
            .verdicts,
        [(0, true)]
    );
    // 0-RTT, which a server can't read without the Initial.
    let mut zero = vec![0xd3, 0, 0, 0, 1, 8];
    zero.extend_from_slice(X);
    zero.extend_from_slice(&[0, 0x40, 20]);
    zero.extend_from_slice(&[0; 20]);
    assert_eq!(
        i.datagram(now, client(), server(), &zero, 1).verdicts,
        [(1, true)]
    );
}

#[test]
fn held_initials_are_dropped_in_time_and_flows_forgotten() {
    let now = Instant::now();
    let ps = initials(Version::V1, X, X, &client_hello("example.org"), 100);
    let mut i = Inspector::default();
    assert!(
        i.datagram(now, client(), server(), &ps[0], 0)
            .verdicts
            .is_empty()
    );
    assert!(i.expire(now + Duration::from_secs(1)).is_empty());
    assert_eq!(i.expire(now + HOLD), [0]);
    // What it read stays: the rest decides it.
    let later = now + HOLD;
    let mut last = None;
    for (n, p) in ps.iter().enumerate().skip(1) {
        last = Some(i.datagram(later, client(), server(), p, n));
    }
    assert_eq!(last.unwrap().hello, hello("example.org"));
    assert_eq!(i.flows.len(), 1);
    i.expire(later + IDLE);
    assert!(i.flows.is_empty() && i.tuples.is_empty() && i.per_machine.is_empty());
}

#[test]
fn a_machine_cant_crowd_out_its_own_flows() {
    let now = Instant::now();
    let ch = client_hello("example.org");
    let mut i = Inspector::default();
    for n in 0..PER_MACHINE {
        let id = (n as u64).to_be_bytes();
        let p = initials(Version::V1, &id, &id, &ch[..50], 100).remove(0);
        assert!(
            i.datagram(now, client(), server(), &p, n)
                .verdicts
                .is_empty()
        );
    }
    let p = initials(Version::V1, Y, Y, &ch, 2000).remove(0);
    assert_eq!(
        i.datagram(now, client(), server(), &p, 0).verdicts,
        [(0, false)]
    );
    let other: SocketAddrV4 = "10.213.0.3:50000".parse().unwrap();
    assert_eq!(
        i.datagram(now, other, server(), &p, 1).verdicts,
        [(1, true)]
    );
}
