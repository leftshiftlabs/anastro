//! The host agent on real KVM: `anastrod hostagent` with Cloud Hypervisor,
//! virtiofsd, taps and nftables, driven over `anastro/agent/1` by a stand-in
//! `apid` and used over `anastro/host/1` as `apid` would. The guest runs a
//! stand-in guest agent (`examples/guest_stub.rs`).
//!
//! Needs root on Linux with /dev/kvm, `cloud-hypervisor` and `virtiofsd` on
//! PATH, `ANASTRO_TEST_GUEST_IMAGE` and `ANASTRO_TEST_ANASTROD`;
//! `tests/kvm.sh` sets all that up in a container. Ignored otherwise.
#![cfg(target_os = "linux")]

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anastro_agent_proto::{
    AGENT_ALPN, DesiredMachine, DesiredState, Environment, ExecEvent, ExecRequest, HOST_ALPN,
    Heartbeat, HeartbeatResponse, MachineSpec, ObservedMachine, ObservedState, RegisterRequest,
    RegisterResponse, SignalRequest, node_proof_message,
};
use anastro_hostagent::{ControlPlaneNode, NodeProof};
use anastro_iroh_transport::{
    self as iroh, Client, EndpointAddr, Method, SecretKey, Signature, TransportAddr,
};
use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use bytes::Bytes;
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

const HOST_LISTEN: &str = "127.0.0.1:17445";

#[derive(Default)]
struct Apid {
    desired: Mutex<Vec<DesiredMachine>>,
    seen: Mutex<Vec<ObservedMachine>>,
    registered: Mutex<Option<RegisterRequest>>,
    registrations: AtomicUsize,
    trusted: Mutex<Vec<String>>,
}

fn apid(state: Arc<Apid>) -> Router {
    Router::new()
        .route(
            "/v1/agent/register",
            post(
                |State(s): State<Arc<Apid>>, Json(req): Json<RegisterRequest>| async move {
                    *s.registered.lock().unwrap() = Some(req);
                    s.registrations.fetch_add(1, Ordering::SeqCst);
                    Json(RegisterResponse {
                        host_id: Uuid::nil(),
                        heartbeat_interval_secs: 1,
                    })
                },
            ),
        )
        .route(
            "/v1/agent/heartbeat",
            post(
                |State(s): State<Arc<Apid>>, Json(beat): Json<Heartbeat>| async move {
                    *s.seen.lock().unwrap() = beat.machines;
                    Json(HeartbeatResponse {
                        desired: s.desired.lock().unwrap().clone(),
                        trusted: s.trusted.lock().unwrap().clone(),
                        heartbeat_interval_secs: 1,
                        benchmark: None,
                    })
                },
            ),
        )
        .with_state(state)
}

async fn eventually<T>(what: &str, limit: Duration, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// `detached` in a plain container; `systemd` (with `ANASTRO_TEST_VM_USER`)
/// in one that boots systemd, as on a node.
fn supervisor() -> String {
    std::env::var("ANASTRO_TEST_SUPERVISOR").unwrap_or_else(|_| "detached".into())
}

fn spawn_agent(dir: &Path, image: &Path) -> tokio::process::Child {
    let anastrod = std::env::var("ANASTRO_TEST_ANASTROD").expect("ANASTRO_TEST_ANASTROD");
    let mut cmd = tokio::process::Command::new(anastrod);
    cmd.arg("hostagent");
    if let Ok(user) = std::env::var("ANASTRO_TEST_VM_USER") {
        cmd.args(["--vm-user", &user]);
    }
    cmd.arg("--state-dir")
        .arg(dir.join("state"))
        .arg("--proof")
        .arg(dir.join("proof.json"))
        .args(["--iroh-listen", HOST_LISTEN])
        .arg("--vm-dir")
        .arg(dir.join("vms"))
        .arg("--guest-image")
        .arg(image)
        .arg("--supervisor")
        .arg(supervisor())
        .args(["--machine-network", "10.213.0.0/24"])
        .args(["--max-memory", "4G"])
        // No vm_disk: a capped filesystem image of its own.
        .args(["--vm-dir-cap", "2G"])
        .env("RUST_LOG", "info")
        .kill_on_drop(true)
        .spawn()
        .expect("starting anastrod hostagent")
}

fn spec(name: &str) -> MachineSpec {
    MachineSpec {
        capabilities: Vec::new(),
        name: name.into(),
        cpus: 1,
        memory_bytes: 512 << 20,
        disk_bytes: 256 << 20,
        environment: Environment::Base,
        env: BTreeMap::from([("FOO".into(), "bar".into())]),
        workspace: None,
        slot: None,
    }
}

fn want(id: Uuid, generation: u64, state: DesiredState, name: &str) -> DesiredMachine {
    DesiredMachine {
        machine_id: id,
        generation,
        state,
        spec: spec(name),
        migrate: None,
        incoming: None,
    }
}

fn seen(apid: &Apid, id: Uuid) -> Option<ObservedMachine> {
    apid.seen
        .lock()
        .unwrap()
        .iter()
        .find(|m| m.machine_id == id)
        .cloned()
}

/// Run `command` in the machine: its stdout, stderr and exit.
async fn sh(client: &Client, id: Uuid, command: &str) -> (String, String, ExecEvent) {
    let req = ExecRequest {
        command: command.into(),
        env: BTreeMap::new(),
        cwd: None,
        timeout_secs: Some(60),
        session: None,
    };
    let resp = client
        .request(
            Method::POST,
            &format!("/v1/machines/{id}/exec"),
            Some(serde_json::to_vec(&req).unwrap()),
        )
        .await
        .unwrap();
    let body = String::from_utf8(resp.body().to_vec()).unwrap();
    assert!(resp.status().is_success(), "{}: {body}", resp.status());
    let (mut out, mut err, mut exit) = (String::new(), String::new(), None);
    for line in body.lines() {
        match serde_json::from_str(line).unwrap() {
            ExecEvent::Stdout { data } => out += &data,
            ExecEvent::Stderr { data } => err += &data,
            e => exit = Some(e),
        }
    }
    eprintln!("$ {command}\n{out}{err}{exit:?}");
    (out, err, exit.expect("an exit"))
}

fn ok() -> ExecEvent {
    ExecEvent::Exit {
        code: Some(0),
        signal: None,
    }
}

fn pid(dir: &Path, id: Uuid) -> u32 {
    let unit = format!("anastro-vm-{id}");
    let text = if supervisor() == "systemd" {
        let out = std::process::Command::new("systemctl")
            .args(["show", "--value", "-p", "MainPID", &unit])
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    } else {
        std::fs::read_to_string(dir.join(format!("vms/run/{unit}.pid"))).unwrap()
    };
    text.trim().parse().unwrap()
}

fn alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .is_ok_and(|s| !s.rsplit_once(')').unwrap().1.trim_start().starts_with('Z'))
}

fn link(name: &str) -> bool {
    std::process::Command::new("ip")
        .args(["link", "show", "dev", name])
        .output()
        .unwrap()
        .status
        .success()
}

fn serial(dir: &Path, id: Uuid) -> String {
    std::fs::read_to_string(dir.join(format!("vms/machines/{id}/serial.log"))).unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs root, /dev/kvm and a guest image: tests/kvm.sh"]
async fn machines_on_kvm() {
    let Some(image) = std::env::var_os("ANASTRO_TEST_GUEST_IMAGE").map(PathBuf::from) else {
        eprintln!("ANASTRO_TEST_GUEST_IMAGE isn't set; skipping");
        return;
    };
    // Under systemd, Cloud Hypervisor's units have a /tmp of their own.
    let base = if supervisor() == "systemd" {
        "/var/lib"
    } else {
        "/tmp"
    };
    let tmp = tempfile::tempdir_in(base).unwrap();
    let dir = tmp.path();

    // The control plane: an endpoint serving anastro/agent/1.
    let state = Arc::new(Apid::default());
    let opts = iroh::Options {
        listen: Some("127.0.0.1:0".parse().unwrap()),
        ..Default::default()
    };
    let cp = iroh::bind(SecretKey::generate(), &opts).await.unwrap();
    state.trusted.lock().unwrap().push(cp.id().to_string());
    let _router = iroh::serve(
        cp.clone(),
        vec![(AGENT_ALPN, iroh::Handler::Router(apid(state.clone())))],
        None,
    );

    // The host agent's key, and the node's proof for it, as machined writes them.
    let host = SecretKey::generate();
    iroh::write_atomic(&dir.join("state/iroh.key"), &host.to_bytes(), 0o600).unwrap();
    let node = SecretKey::generate();
    let proof = NodeProof::sign(
        &node,
        "node1",
        host.public(),
        vec![ControlPlaneNode {
            name: "cp1".into(),
            endpoint_id: cp.id().to_string(),
            addrs: cp.bound_sockets(),
            relay_url: None,
        }],
        None,
    );
    let proof_json = serde_json::to_vec(&proof).unwrap();
    std::fs::write(dir.join("proof.json"), proof_json).unwrap();

    let mut agent = spawn_agent(dir, &image);
    let registered = eventually("registration", Duration::from_secs(60), || {
        state.registered.lock().unwrap().clone()
    })
    .await;
    let sig: [u8; 64] = data_encoding::HEXLOWER
        .decode(registered.node_proof.as_bytes())
        .unwrap()
        .try_into()
        .unwrap();
    node.public()
        .verify(
            &node_proof_message(&host.public().to_string()),
            &Signature::from_bytes(&sig),
        )
        .expect("the node's proof for the host agent's key");
    let inv = &registered.inventory;
    eprintln!("inventory: {inv:?}");
    assert_eq!(registered.node, "node1");
    assert!(inv.hypervisor.starts_with("cloud-hypervisor"), "{inv:?}");
    assert_eq!(inv.environments, ["base"]);
    assert!(inv.cpus > 0 && inv.memory_bytes <= 4 << 30);
    assert!(
        inv.disk_bytes > 1 << 30 && inv.disk_bytes <= 2 << 30,
        "the capped image"
    );
    let mounts = std::fs::read_to_string("/proc/self/mounts").unwrap();
    let vm_dir = dir.join("vms");
    let vm_options = mounts
        .lines()
        .filter_map(|line| {
            let fields: Vec<_> = line.split_whitespace().collect();
            let [_, mount_point, _, options, ..] = fields.as_slice() else {
                return None;
            };
            (*mount_point == vm_dir.to_str().unwrap()).then_some(*options)
        })
        .next()
        .expect("the capped VM filesystem mount");
    for required in anastro_agent_proto::WORKSPACE_MOUNT_POLICY {
        assert!(
            vm_options.split(',').any(|option| option == required),
            "VM storage is missing {required}: {vm_options}"
        );
    }

    // A machine.
    let m = Uuid::new_v4();
    *state.desired.lock().unwrap() = vec![want(m, 1, DesiredState::Running, "box-one")];
    let started = Instant::now();
    let deadline = started + Duration::from_secs(120);
    let running = loop {
        if let Some(o) = seen(&state, m).filter(|o| o.state == ObservedState::Running) {
            break o;
        }
        if Instant::now() > deadline {
            panic!(
                "never running: {:?}\nserial:\n{}",
                seen(&state, m),
                serial(dir, m)
            );
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    eprintln!("running in {:?}: {running:?}", started.elapsed());
    assert_eq!(running.ip.as_deref(), Some("10.213.0.2"));
    assert_eq!(running.generation, 1);

    let host_addr = || {
        EndpointAddr::new(host.public()).with_addrs([TransportAddr::Ip(
            HOST_LISTEN.parse::<SocketAddr>().unwrap(),
        )])
    };
    let client = Client::connect(&cp, host_addr(), HOST_ALPN).await.unwrap();

    let (out, err, exit) = sh(&client, m, "echo hello; echo oops >&2; echo $FOO; hostname").await;
    assert_eq!(exit, ok());
    assert_eq!(out, "hello\nbar\nbox-one\n");
    assert_eq!(err, "oops\n");
    let (_, _, exit) = sh(&client, m, "exit 3").await;
    assert_eq!(
        exit,
        ExecEvent::Exit {
            code: Some(3),
            signal: None
        }
    );

    // Its disk and its workspace.
    let (out, _, _) = sh(&client, m, "grep -E ' /(rw|workspace) ' /proc/mounts").await;
    assert!(out.contains("/dev/vdb /rw ext4"), "{out}");
    assert!(out.contains("workspace /workspace virtiofs"), "{out}");
    let workspace_options = out
        .lines()
        .find_map(|line| {
            let fields: Vec<_> = line.split_whitespace().collect();
            (fields.get(1) == Some(&"/workspace")).then(|| *fields.get(3).unwrap())
        })
        .expect("workspace mount options");
    for required in anastro_agent_proto::WORKSPACE_MOUNT_POLICY {
        assert!(
            workspace_options
                .split(',')
                .any(|option| option == required),
            "workspace is missing {required}: {out}"
        );
    }
    sh(
        &client,
        m,
        "echo from-guest > /workspace/hello && echo kept > /rw/marker && sync",
    )
    .await;
    let shared = dir.join(format!("vms/workspaces/{m}/hello"));
    assert_eq!(std::fs::read_to_string(&shared).unwrap(), "from-guest\n");

    // Its network: out to the internet, nowhere else.
    let (out, _, _) = sh(&client, m, "ip -4 -o addr show eth0").await;
    assert!(out.contains("10.213.0.2/24"), "{out}");
    let (_, _, exit) = sh(&client, m, "ping -c1 -W5 1.1.1.1").await;
    assert_eq!(exit, ok(), "egress through NAT");
    let (_, _, exit) = sh(&client, m, "nslookup example.com").await;
    assert_eq!(exit, ok(), "DNS");

    let listener = tokio::net::TcpListener::bind("0.0.0.0:18080")
        .await
        .unwrap();
    let accepted = Arc::new(AtomicUsize::new(0));
    tokio::spawn({
        let accepted = accepted.clone();
        async move {
            while listener.accept().await.is_ok() {
                accepted.fetch_add(1, Ordering::SeqCst);
            }
        }
    });
    let uplink = String::from_utf8(
        std::process::Command::new("sh")
            .args([
                "-c",
                "ip -4 -o route get 1.1.1.1 | sed -n 's/.* src \\([0-9.]*\\).*/\\1/p'",
            ])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_owned();
    for target in ["10.213.0.1", uplink.as_str()] {
        let (_, _, exit) = sh(&client, m, &format!("nc -w 3 {target} 18080 </dev/null")).await;
        assert_ne!(exit, ok(), "reached the host at {target}");
    }
    assert_eq!(
        accepted.load(Ordering::SeqCst),
        0,
        "the host took a machine's connection"
    );

    // Another machine: unreachable from the first.
    let n = Uuid::new_v4();
    *state.desired.lock().unwrap() = vec![
        want(m, 1, DesiredState::Running, "box-one"),
        want(n, 1, DesiredState::Running, "box-two"),
    ];
    let other = eventually("a second machine", Duration::from_secs(120), || {
        seen(&state, n).filter(|o| o.state == ObservedState::Running)
    })
    .await;
    assert_eq!(other.ip.as_deref(), Some("10.213.0.3"));
    let (_, _, exit) = sh(&client, n, "true").await;
    assert_eq!(exit, ok());
    let (_, _, exit) = sh(&client, m, "ping -c1 -W2 10.213.0.3").await;
    assert_ne!(exit, ok(), "machine to machine");
    // Nor from an address that isn't its own.
    let (_, _, exit) = sh(
        &client,
        m,
        "ip addr add 10.213.0.50/24 dev eth0 && ping -I 10.213.0.50 -c1 -W2 1.1.1.1; r=$?; ip addr del 10.213.0.50/24 dev eth0; exit $r",
    )
    .await;
    assert_ne!(exit, ok(), "a spoofed address got out");
    *state.desired.lock().unwrap() = vec![want(m, 1, DesiredState::Running, "box-one")];
    eventually("the second machine gone", Duration::from_secs(60), || {
        seen(&state, n).is_none().then_some(())
    })
    .await;
    assert!(!dir.join(format!("vms/machines/{n}")).exists());
    assert!(!link("antap2"));

    // A signal for a running command.
    let sleeping = {
        let client = client.clone();
        tokio::spawn(async move { sh(&client, m, "sleep 30").await })
    };
    tokio::time::sleep(Duration::from_secs(2)).await;
    let resp = client
        .request(
            Method::POST,
            &format!("/v1/machines/{m}/signal"),
            Some(serde_json::to_vec(&SignalRequest { signal: 15 }).unwrap()),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), 204);
    let (_, _, exit) = tokio::time::timeout(Duration::from_secs(10), sleeping)
        .await
        .expect("the signal ended it")
        .unwrap();
    assert_eq!(
        exit,
        ExecEvent::Exit {
            code: None,
            signal: Some(15)
        }
    );

    // A terminal.
    let req = hyper::Request::builder()
        .uri(format!("/v1/machines/{m}/terminal?rows=24&cols=80"))
        .header("host", "anastro")
        .header("connection", "upgrade")
        .header("upgrade", "anastro-terminal")
        .body(http_body_util::Full::new(Bytes::new()))
        .unwrap();
    let resp = client.send_streaming(req).await.unwrap();
    assert_eq!(resp.status(), 101);
    let mut term = TokioIo::new(hyper::upgrade::on(resp).await.unwrap());
    term.write_all(b"echo term-$((40 + 2))\n").await.unwrap();
    let mut got = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut buf = [0u8; 1024];
        while !String::from_utf8_lossy(&got).contains("term-42") {
            let n = term.read(&mut buf).await.unwrap();
            assert!(n > 0, "terminal closed: {}", String::from_utf8_lossy(&got));
            got.extend_from_slice(&buf[..n]);
        }
    })
    .await
    .expect("terminal output");
    drop(term);

    // The host agent restarts: the VM keeps running and is adopted.
    let vm = pid(dir, m);
    if supervisor() == "systemd" {
        let cgroup = std::fs::read_to_string(format!("/proc/{vm}/cgroup")).unwrap();
        assert!(cgroup.contains("/workloads.slice/"), "{cgroup}");
        if let Ok(user) = std::env::var("ANASTRO_TEST_VM_USER") {
            let out = std::process::Command::new("ps")
                .args(["-o", "user=", "-p", &vm.to_string()])
                .output()
                .unwrap();
            assert_eq!(String::from_utf8(out.stdout).unwrap().trim(), user);
        }
    }
    agent.start_kill().unwrap();
    agent.wait().await.unwrap();
    assert!(alive(vm), "the VM outlives the host agent");
    let before = state.registrations.load(Ordering::SeqCst);
    let mut agent = spawn_agent(dir, &image);
    eventually("registering again", Duration::from_secs(60), || {
        (state.registrations.load(Ordering::SeqCst) > before).then_some(())
    })
    .await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(seen(&state, m).unwrap().state, ObservedState::Running);
    assert_eq!(pid(dir, m), vm, "adopted, not restarted");
    let client = Client::connect(&cp, host_addr(), HOST_ALPN).await.unwrap();
    let (out, _, _) = sh(&client, m, "cat /workspace/hello").await;
    assert_eq!(out, "from-guest\n");

    // Stopped: compute released, disk kept.
    *state.desired.lock().unwrap() = vec![want(m, 2, DesiredState::Stopped, "box-one")];
    eventually("stopped", Duration::from_secs(60), || {
        seen(&state, m).filter(|o| o.state == ObservedState::Stopped && o.generation == 2)
    })
    .await;
    assert!(!alive(vm));
    assert!(!link("antap1"));
    assert!(dir.join(format!("vms/machines/{m}/rw.img")).exists());

    *state.desired.lock().unwrap() = vec![want(m, 3, DesiredState::Running, "box-one")];
    eventually("running again", Duration::from_secs(120), || {
        seen(&state, m).filter(|o| o.state == ObservedState::Running && o.generation == 3)
    })
    .await;
    let (out, _, _) = sh(&client, m, "cat /rw/marker").await;
    assert_eq!(out, "kept\n", "its disk across a stop");

    // Destroyed: nothing left.
    *state.desired.lock().unwrap() = vec![];
    eventually("destroyed", Duration::from_secs(60), || {
        seen(&state, m).is_none().then_some(())
    })
    .await;
    assert!(!dir.join(format!("vms/machines/{m}")).exists());
    assert!(!dir.join(format!("vms/workspaces/{m}")).exists());
    assert!(!link("antap1"));

    agent.start_kill().unwrap();
    agent.wait().await.unwrap();
    let _ = std::process::Command::new("umount")
        .arg(dir.join("vms"))
        .status();
}
