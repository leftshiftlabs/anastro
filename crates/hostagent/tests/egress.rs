//! The egress proxy behind the machines' own firewall rules: a "machine" in
//! one network namespace, "the internet" in another, and the host's
//! nftables between them, as `net.rs` writes them. Needs root, `ip`, `nft`
//! and `curl`: `nix/kvm-e2e/linux-test.sh -p anastro-hostagent --test egress`.
#![cfg(target_os = "linux")]

use std::net::{Ipv4Addr, SocketAddr};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anastro_hostagent::net::{DEFAULT_DENY, Egress, Network};
use axum::Json;
use axum::extract::Path;
use axum::routing::{get, post};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const MACHINE: &str = "anegm";
const WEB: &str = "anegw";
const WEB_IP: &str = "198.51.100.2";

fn sh(cmd: &str) -> (bool, String) {
    let out = Command::new("sh").arg("-c").arg(cmd).output().unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr),
    )
}

fn must(cmd: &str) {
    let (ok, out) = sh(cmd);
    assert!(ok, "{cmd}: {out}");
}

struct Topology;

impl Topology {
    fn up() -> Self {
        let t = Topology;
        t.down();
        for cmd in [
            format!("ip netns add {MACHINE}"),
            format!("ip netns add {WEB}"),
            format!("ip link add anegh0 type veth peer name anegm0 netns {MACHINE}"),
            "ip addr add 10.213.0.1/16 dev anegh0".into(),
            "ip link set anegh0 up".into(),
            format!("ip -n {MACHINE} addr add 10.213.0.2/16 dev anegm0"),
            format!("ip -n {MACHINE} link set anegm0 up"),
            format!("ip -n {MACHINE} link set lo up"),
            format!("ip -n {MACHINE} route add default via 10.213.0.1"),
            format!("ip link add anegh1 type veth peer name anegw0 netns {WEB}"),
            "ip addr add 198.51.100.1/24 dev anegh1".into(),
            "ip link set anegh1 up".into(),
            format!("ip -n {WEB} addr add {WEB_IP}/24 dev anegw0"),
            format!("ip -n {WEB} link set anegw0 up"),
            format!("ip -n {WEB} link set lo up"),
            format!("ip -n {WEB} route add default via 198.51.100.1"),
            "sysctl -qw net.ipv4.ip_forward=1".into(),
        ] {
            must(&cmd);
        }
        t
    }

    fn down(&self) {
        for cmd in [
            format!("ip netns del {MACHINE}"),
            format!("ip netns del {WEB}"),
            "ip link del anegh0".into(),
            "ip link del anegh1".into(),
            "nft delete table inet anastro-machines".into(),
            "nft delete table bridge anastro-machines".into(),
        ] {
            let _ = sh(&format!("{cmd} 2>/dev/null"));
        }
    }
}

impl Drop for Topology {
    fn drop(&mut self) {
        self.down();
    }
}

fn ago(secs: i64) -> String {
    (time::OffsetDateTime::now_utc() - time::Duration::seconds(secs))
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap()
}

/// What the internet's port 443 heard: each connection's SNI.
type Heard = Arc<Mutex<Vec<Option<String>>>>;

/// "The internet", in its namespace: a port 443 that only notes what it
/// was asked for, a port 80 that answers `direct`, and the npm registry
/// and OSV on 8080.
fn internet(heard: Heard) {
    std::thread::spawn(move || {
        let ns = std::fs::File::open(format!("/run/netns/{WEB}")).unwrap();
        nix::sched::setns(ns, nix::sched::CloneFlags::CLONE_NEWNET).unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let tls = tokio::net::TcpListener::bind((WEB_IP, 443)).await.unwrap();
            tokio::spawn(async move {
                loop {
                    let (mut s, _) = tls.accept().await.unwrap();
                    let heard = heard.clone();
                    tokio::spawn(async move {
                        let mut buf = Vec::new();
                        let mut chunk = [0u8; 4096];
                        loop {
                            match anastro_egress::sniff::client_hello(&buf) {
                                anastro_egress::sniff::Sniffed::More => {}
                                anastro_egress::sniff::Sniffed::Host(h) => {
                                    heard.lock().unwrap().push(h);
                                    break;
                                }
                                anastro_egress::sniff::Sniffed::Other => break,
                            }
                            match s.read(&mut chunk).await {
                                Ok(n) if n > 0 => buf.extend_from_slice(&chunk[..n]),
                                _ => break,
                            }
                        }
                    });
                }
            });
            let plain = tokio::net::TcpListener::bind((WEB_IP, 80)).await.unwrap();
            tokio::spawn(async move {
                loop {
                    let (mut s, _) = plain.accept().await.unwrap();
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let _ = s.read(&mut buf).await;
                        let _ = s
                            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\ndirect")
                            .await;
                    });
                }
            });
            let app = axum::Router::new()
                .route(
                    "/npm/{name}",
                    get(|Path(name): Path<String>| async move {
                        Json(json!({
                            "name": name,
                            "dist-tags": {"latest": "1.1.0"},
                            "versions": {
                                "1.0.0": {"name": name, "version": "1.0.0", "dist": {"tarball": format!("http://{WEB_IP}:8080/npm/{name}/-/{name}-1.0.0.tgz")}},
                                "1.1.0": {"name": name, "version": "1.1.0", "dist": {"tarball": format!("http://{WEB_IP}:8080/npm/{name}/-/{name}-1.1.0.tgz")}}
                            },
                            "time": {"1.0.0": ago(30 * 86400), "1.1.0": ago(3600)}
                        }))
                    }),
                )
                .route(
                    "/npm/{name}/-/{file}",
                    get(|Path((_, file)): Path<(String, String)>| async move { file }),
                )
                .route(
                    "/osv/v1/query",
                    post(|Json(q): Json<Value>| async move {
                        let name = q["package"]["name"].as_str().unwrap_or("").to_owned();
                        let vulns = if name == "evil" {
                            json!([{"id": "MAL-2025-7", "affected": [{"package": {"name": "evil", "ecosystem": "npm"}, "versions": ["1.0.0"]}]}])
                        } else {
                            json!([])
                        };
                        Json(json!({ "vulns": vulns }))
                    }),
                );
            let api = tokio::net::TcpListener::bind((WEB_IP, 8080)).await.unwrap();
            axum::serve(api, app).await.unwrap();
        });
    });
}

/// What the internet's UDP 443 heard: each datagram.
type Datagrams = Arc<Mutex<Vec<Vec<u8>>>>;

fn udp_internet(heard: Datagrams) {
    std::thread::spawn(move || {
        let ns = std::fs::File::open(format!("/run/netns/{WEB}")).unwrap();
        nix::sched::setns(ns, nix::sched::CloneFlags::CLONE_NEWNET).unwrap();
        let s = std::net::UdpSocket::bind((WEB_IP, 443)).unwrap();
        let mut buf = [0u8; 65536];
        loop {
            let (n, _) = s.recv_from(&mut buf).unwrap();
            heard.lock().unwrap().push(buf[..n].to_vec());
        }
    });
}

/// Datagrams from the machine, from one port, to the internet's UDP 443.
fn send_from_machine(datagrams: Vec<Vec<u8>>) {
    std::thread::spawn(move || {
        let ns = std::fs::File::open(format!("/run/netns/{MACHINE}")).unwrap();
        nix::sched::setns(ns, nix::sched::CloneFlags::CLONE_NEWNET).unwrap();
        let s = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
        s.connect((WEB_IP, 443)).unwrap();
        for d in datagrams {
            s.send(&d).unwrap();
        }
    })
    .join()
    .unwrap();
}

fn in_machine(curl: &str) -> (bool, String) {
    sh(&format!(
        "ip netns exec {MACHINE} curl -sS --max-time 10 {curl}"
    ))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn machines_web_connections_go_through_the_proxy() {
    if !rustix::process::geteuid().is_root() || !sh("command -v nft && command -v curl").0 {
        eprintln!("needs root, nft and curl; skipping");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let machines = dir.path().join("egress.json");
    let _net = Topology::up();
    let heard: Heard = Arc::default();
    internet(heard.clone());

    let network = Network {
        bridge: "anegh0".into(),
        cidr: "10.213.0.0/16".parse().unwrap(),
        dns: Vec::new(),
        deny: DEFAULT_DENY.iter().map(|s| (*s).to_owned()).collect(),
        tap_user: None,
        egress: Some(Egress {
            port: anastro_egress::PORT,
            machines: machines.clone(),
        }),
    };
    network.apply(&[], &[]).await.unwrap();

    let pem = anastro_egress::ca::generate().unwrap();
    let cert = &pem[..pem.find("-----BEGIN PRIVATE KEY-----").unwrap()];
    let ca_file = dir.path().join("ca.pem");
    std::fs::write(&ca_file, cert).unwrap();
    let id = uuid::Uuid::now_v7();
    let tell = |ca: Option<String>, ip: &str| {
        let m = anastro_egress::Machines {
            machines: vec![anastro_egress::Machine {
                id,
                ip: ip.parse::<Ipv4Addr>().unwrap(),
                ca,
            }],
        };
        std::fs::write(&machines, serde_json::to_vec(&m).unwrap()).unwrap();
    };
    tell(Some(pem.clone()), "10.213.0.2");

    let args = anastro_egress::Args {
        machine_network: "10.213.0.0/16".into(),
        port: anastro_egress::PORT,
        machines: machines.clone(),
        report: dir.path().join("report.sock"),
        firewall: anastro_egress::firewall::Args {
            cooldown: "1d".into(),
            cooldown_exempt: Vec::new(),
            fail_open: false,
            npm_upstream: format!("http://{WEB_IP}:8080/npm/"),
            pypi_upstream: format!("http://{WEB_IP}:8080/simple/"),
            pypi_files_upstream: format!("http://{WEB_IP}:8080/files/"),
            crates_index_upstream: "https://index.crates.io/".into(),
            crates_upstream: "https://static.crates.io/".into(),
            go_upstream: "https://proxy.golang.org/".into(),
            rubygems_upstream: "https://rubygems.org/".into(),
            maven_upstream: "https://repo.maven.apache.org/maven2/".into(),
            osv: format!("http://{WEB_IP}:8080/osv/"),
        },
    };
    tokio::spawn(anastro_egress::run(args));
    let addr = SocketAddr::from(([10, 213, 0, 1], anastro_egress::PORT));
    for _ in 0..100 {
        if tokio::net::TcpStream::connect(addr).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let registry = format!(
        "--cacert {} --resolve registry.npmjs.org:443:{WEB_IP}",
        ca_file.display()
    );
    let curl = |args: String| async move {
        tokio::task::spawn_blocking(move || in_machine(&args))
            .await
            .unwrap()
    };

    // The registry's: checked, with the machine's own CA.
    let (ok, out) = curl(format!(
        "{registry} -H 'Accept: application/vnd.npm.install-v1+json' https://registry.npmjs.org/lodash"
    ))
    .await;
    assert!(ok, "{out}");
    let doc: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        doc["versions"]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        ["1.0.0"],
        "1.1.0 is an hour old"
    );
    assert_eq!(doc["dist-tags"]["latest"], "1.0.0");
    let (_, code) = curl(format!(
        "{registry} -o /dev/null -w '%{{http_code}}' https://registry.npmjs.org/evil/-/evil-1.0.0.tgz"
    ))
    .await;
    assert_eq!(code, "403");
    let (_, body) = curl(format!(
        "{registry} https://registry.npmjs.org/evil/-/evil-1.1.0.tgz"
    ))
    .await;
    assert_eq!(body, "evil-1.1.0.tgz");
    assert!(
        heard.lock().unwrap().is_empty(),
        "nothing reached the real 443"
    );

    // Anything else: passed on as it was, to where it was going.
    let _ = curl(format!(
        "-k --resolve example.com:443:{WEB_IP} https://example.com/"
    ))
    .await;
    let (ok, out) = curl(format!("http://{WEB_IP}/")).await;
    assert!(ok && out == "direct", "{out}");
    assert_eq!(*heard.lock().unwrap(), [Some("example.com".to_owned())]);

    // QUIC: its handshake read, then out as it was, but not to the
    // registries, which fall back to TCP.
    use anastro_egress::quic::testing::{Version, client_hello, initials};
    let quic: Datagrams = Arc::default();
    udp_internet(quic.clone());
    tokio::time::sleep(Duration::from_millis(200)).await;
    let id = b"anastro1";
    let mut out = initials(Version::V1, id, id, &client_hello("example.org"), 60);
    assert!(out.len() > 1, "a ClientHello over several Initials");
    // The connection's data, short-header: never queued.
    out.push(vec![0x40, 1, 2, 3]);
    send_from_machine(out.clone());
    tokio::time::sleep(Duration::from_millis(500)).await;
    // The data first: the handshake was held until it could be read.
    let mut got = quic.lock().unwrap().clone();
    assert_eq!(got.remove(0), out.pop().unwrap());
    assert_eq!(got, out);
    let id = b"anastro2";
    send_from_machine(initials(
        Version::V1,
        id,
        id,
        &client_hello("registry.npmjs.org"),
        60,
    ));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        quic.lock().unwrap().len(),
        out.len() + 1,
        "the registry's dropped"
    );

    // A machine booted before the firewall came on, which doesn't trust a
    // CA yet: its registry connections pass too.
    tell(None, "10.213.0.2");
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let _ = curl(format!("{registry} https://registry.npmjs.org/lodash")).await;
    assert_eq!(
        heard.lock().unwrap().last().cloned().flatten().as_deref(),
        Some("registry.npmjs.org")
    );

    // One the host agent hasn't told it of: refused, not passed.
    tell(None, "10.213.0.99");
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let n = heard.lock().unwrap().len();
    let (ok, _) = curl(format!("{registry} https://registry.npmjs.org/lodash")).await;
    assert!(!ok);
    assert_eq!(heard.lock().unwrap().len(), n);
}
