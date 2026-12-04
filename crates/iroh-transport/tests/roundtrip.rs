use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anastro_iroh_transport::Method;
use anastro_iroh_transport::{
    API_ALPN, Client, Endpoint, EndpointAddr, Enrolled, Handler, NODE_ALPN, OBJECTS_ALPN, Options,
    Peer, Relay, RelayUrl, SecretKey, bind, bind_vouched, load_or_create_key, serve,
    serve_forwarded, serve_forwarded_checked, serve_with_objects,
};
use axum::{Extension, Router, routing::get};
use iroh::endpoint::{Builder, ConnectError, ConnectingError, ConnectionError, RelayMode, presets};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn app() -> Router {
    Router::new().route(
        "/whoami",
        get(|Extension(Peer(id)): Extension<Peer>| async move { id.to_string() }),
    )
}

fn api() -> Vec<(&'static [u8], Handler)> {
    vec![(API_ALPN, Handler::Router(app()))]
}

fn local() -> Options {
    Options {
        listen: Some("127.0.0.1:0".parse().unwrap()),
        ..Default::default()
    }
}

fn direct(ep: &Endpoint) -> EndpointAddr {
    EndpointAddr::new(ep.id()).with_ip_addr(ep.bound_sockets()[0])
}

async fn whoami(
    client_key: SecretKey,
    opts: &Options,
    addr: EndpointAddr,
) -> anyhow::Result<String> {
    let ep = bind(client_key, opts).await?;
    let client = tokio::time::timeout(Duration::from_secs(5), Client::connect(&ep, addr, API_ALPN))
        .await??;
    let resp = client.get("/whoami").await?;
    anyhow::ensure!(resp.status() == 200, "status {}", resp.status());
    Ok(String::from_utf8(resp.body().to_vec())?)
}

#[tokio::test]
async fn connections_use_post_quantum_key_exchange() {
    let server = bind(SecretKey::generate(), &local()).await.unwrap();
    let addr = direct(&server);
    let _router = serve(server, api(), None);

    let ep = bind(SecretKey::generate(), &local()).await.unwrap();
    let conn = ep.connect(addr, API_ALPN).await.unwrap();
    let data = conn
        .handshake_data()
        .unwrap()
        .downcast::<noq::crypto::rustls::HandshakeData>()
        .unwrap();
    assert_eq!(
        data.negotiated_key_exchange_group,
        Some(rustls::NamedGroup::X25519MLKEM768),
    );
}

async fn classical_endpoint() -> Endpoint {
    let mut provider = rustls::crypto::aws_lc_rs::default_provider();
    provider
        .kx_groups
        .retain(|group| group.name() == rustls::NamedGroup::X25519);
    Builder::new(presets::Minimal)
        .crypto_provider(Arc::new(provider))
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0".parse::<std::net::SocketAddr>().unwrap())
        .unwrap()
        .relay_mode(RelayMode::Disabled)
        .bind()
        .await
        .unwrap()
}

#[tokio::test]
async fn rejects_an_incoming_classical_only_peer_even_on_open_alpn() {
    use anastro_iroh_transport::UNSEAL_ALPN;

    let enrolled = Enrolled::fixed([]);
    let opts = Options {
        enrolled: Some(enrolled.clone()),
        ..local()
    };
    let server = bind(SecretKey::generate(), &opts).await.unwrap();
    let addr = direct(&server);
    let router = serve(
        server,
        vec![(UNSEAL_ALPN, Handler::Router(app()))],
        Some(enrolled),
    );
    let client = classical_endpoint().await;
    let reason = tokio::time::timeout(Duration::from_secs(5), async {
        match client.connect(addr, UNSEAL_ALPN).await {
            Ok(conn) => conn.closed().await,
            Err(
                ConnectError::Connecting {
                    source: ConnectingError::ConnectionError { source, .. },
                    ..
                }
                | ConnectError::Connection { source, .. },
            ) => source,
            Err(err) => panic!("unexpected connection failure: {err}"),
        }
    })
    .await
    .expect("server must close the classical-only connection");
    let ConnectionError::ApplicationClosed(close) = reason else {
        panic!("expected a hybrid key exchange rejection, got {reason:?}");
    };
    assert_eq!(close.error_code, 426u32.into());
    assert_eq!(&close.reason[..], b"X25519MLKEM768 required");
    router.shutdown().await.unwrap();
}

#[tokio::test]
async fn rejects_an_outgoing_connection_to_a_classical_only_peer() {
    let server = classical_endpoint().await;
    let addr = direct(&server);
    let router = serve(server, api(), None);
    let client = bind(SecretKey::generate(), &local()).await.unwrap();
    let result = tokio::time::timeout(Duration::from_secs(5), client.connect(addr, API_ALPN))
        .await
        .expect("client must reject the classical-only connection");
    assert!(
        matches!(
            result,
            Err(ConnectError::Connecting {
                source: ConnectingError::LocallyRejected { .. },
                ..
            })
        ),
        "expected the outgoing connection to be rejected locally, got {result:?}"
    );
    router.shutdown().await.unwrap();
}

#[tokio::test]
async fn http_over_iroh_sees_the_peer() {
    let server = bind(SecretKey::generate(), &local()).await.unwrap();
    let addr = direct(&server);
    let router = serve(server, api(), None);

    let key = SecretKey::generate();
    let id = key.public();
    let ep = bind(key, &local()).await.unwrap();
    let client = Client::connect(&ep, addr, API_ALPN).await.unwrap();
    for _ in 0..2 {
        let resp = client.get("/whoami").await.unwrap();
        assert_eq!(resp.status(), 200);
        assert_eq!(resp.body(), id.to_string().as_bytes());
    }
    assert_eq!(client.get("/nope").await.unwrap().status(), 404);
    router.shutdown().await.unwrap();
}

#[tokio::test]
async fn unenrolled_peers_are_rejected_after_the_handshake() {
    let friend = SecretKey::generate();
    let enrolled = Enrolled::fixed([friend.public()]);
    let opts = Options {
        enrolled: Some(enrolled.clone()),
        ..local()
    };
    let server = bind(SecretKey::generate(), &opts).await.unwrap();
    let addr = direct(&server);
    let router = serve(server, api(), Some(enrolled));

    assert_eq!(
        whoami(friend.clone(), &local(), addr.clone())
            .await
            .unwrap(),
        friend.public().to_string()
    );
    assert!(whoami(SecretKey::generate(), &local(), addr).await.is_err());
    router.shutdown().await.unwrap();
}

#[tokio::test]
async fn objects_alpn_rejects_unknown_peers_before_http() {
    let friend = SecretKey::generate();
    let enrolled = Enrolled::fixed([friend.public()]);
    let opts = Options {
        enrolled: Some(enrolled.clone()),
        ..local()
    };
    let server = bind(SecretKey::generate(), &opts).await.unwrap();
    let addr = direct(&server);
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = requests.clone();
    let app = Router::new().fallback(move || {
        let seen = seen.clone();
        async move {
            seen.fetch_add(1, Ordering::SeqCst);
            "ok"
        }
    });
    let router = serve(
        server,
        vec![(OBJECTS_ALPN, Handler::Router(app))],
        Some(enrolled),
    );

    let stranger = bind(SecretKey::generate(), &local()).await.unwrap();
    let client = Client::connect(&stranger, addr, OBJECTS_ALPN)
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(5), client.get("/"))
            .await
            .unwrap()
            .is_err()
    );
    assert_eq!(requests.load(Ordering::SeqCst), 0);
    router.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_gateway_admits_the_config_nodes_on_objects_only() {
    // Workers don't enroll themselves; the signed config names them.
    let worker = SecretKey::generate();
    let enrolled = Enrolled::fixed(std::iter::empty());
    let nodes = Enrolled::fixed([worker.public()]);
    let opts = Options {
        enrolled: Some(enrolled.clone()),
        objects: Some(nodes.clone()),
        ..local()
    };
    let server = bind(SecretKey::generate(), &opts).await.unwrap();
    let addr = direct(&server);
    let router = serve_with_objects(
        server,
        vec![
            (OBJECTS_ALPN, Handler::Router(app())),
            (API_ALPN, Handler::Router(app())),
        ],
        Some(enrolled),
        Some(nodes),
    );

    let ep = bind(worker.clone(), &local()).await.unwrap();
    let objects = Client::connect(&ep, addr.clone(), OBJECTS_ALPN)
        .await
        .unwrap();
    let resp = tokio::time::timeout(Duration::from_secs(5), objects.get("/whoami"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.body(), worker.public().to_string().as_bytes());

    if let Ok(api) = Client::connect(&ep, addr, API_ALPN).await {
        assert!(
            tokio::time::timeout(Duration::from_secs(5), api.get("/whoami"))
                .await
                .unwrap()
                .is_err()
        );
    }
    router.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_node_reaches_a_peer_it_does_not_enroll() {
    // A worker enrolls only the operators, yet dials storage nodes' gateways.
    let worker = SecretKey::generate();
    let gateway_enrolled = Enrolled::fixed([worker.public()]);
    let gateway = bind(
        SecretKey::generate(),
        &Options {
            enrolled: Some(gateway_enrolled.clone()),
            ..local()
        },
    )
    .await
    .unwrap();
    let addr = direct(&gateway);
    let router = serve(gateway, api(), Some(gateway_enrolled));

    let worker_opts = Options {
        enrolled: Some(Enrolled::fixed([SecretKey::generate().public()])),
        ..local()
    };
    assert_eq!(
        whoami(worker.clone(), &worker_opts, addr).await.unwrap(),
        worker.public().to_string()
    );
    router.shutdown().await.unwrap();
}

#[tokio::test]
async fn revoking_a_peer_closes_its_live_connection() {
    let dir = tempdir();
    let file = dir.join("enrolled");
    let friend = SecretKey::generate();
    std::fs::write(&file, format!("{}\n", friend.public())).unwrap();
    let enrolled = Enrolled::watch_file(file.clone());

    let opts = Options {
        enrolled: Some(enrolled.clone()),
        ..local()
    };
    let server = bind(SecretKey::generate(), &opts).await.unwrap();
    let addr = direct(&server);
    let router = serve(server, api(), Some(enrolled));

    let ep = bind(friend, &local()).await.unwrap();
    let client = Client::connect(&ep, addr, API_ALPN).await.unwrap();
    assert_eq!(client.get("/whoami").await.unwrap().status(), 200);

    std::fs::write(&file, "# nobody\n").unwrap();
    let mut closed = false;
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if client.get("/whoami").await.is_err() {
            closed = true;
            break;
        }
    }
    assert!(closed, "revoked peer kept its connection");
    router.shutdown().await.unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

/// A proving client's ML-DSA proof verifies against the binding the server
/// derives for the same connection, served here and forwarded alike; a
/// non-proving client sends none (§4.4).
#[tokio::test]
async fn session_proofs_verify_against_the_connections_binding() {
    async fn check(
        binding: Option<Extension<anastro_iroh_transport::Binding>>,
        headers: axum::http::HeaderMap,
    ) -> String {
        let Some(Extension(binding)) = binding else {
            return "no binding".into();
        };
        let Some(proof) = headers
            .get(anastro_iroh_transport::PROOF_HEADER)
            .and_then(|v| v.to_str().ok())
        else {
            return "no proof".into();
        };
        let (public, sig) = anastro_iroh_transport::proof_parts(proof).unwrap();
        let public = anastro_pqsig::PqPublic::from_base64(public).unwrap();
        let sig = anastro_pqsig::decode_signature(sig).unwrap();
        match public.verify(&binding.message(), &sig) {
            Ok(()) => public.fingerprint().to_string(),
            Err(_) => "bad".into(),
        }
    }
    let proved = || Router::new().route("/proof", get(check));
    let dir = tempdir();
    let socket = dir.join("api.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let forwarded = tokio::spawn(serve_forwarded(listener, proved()));
    let server = bind(SecretKey::generate(), &local()).await.unwrap();
    let addr = direct(&server);
    let router = serve(
        server,
        vec![
            (NODE_ALPN, Handler::Router(proved())),
            (API_ALPN, Handler::Forward(socket)),
        ],
        None,
    );

    let key = SecretKey::generate();
    let fingerprint = anastro_pqsig::PqKey::from_ed25519_seed(&key.to_bytes())
        .public()
        .fingerprint()
        .to_string();
    let ep = bind(key.clone(), &local()).await.unwrap();
    for alpn in [NODE_ALPN, API_ALPN] {
        let plain = Client::connect(&ep, addr.clone(), alpn).await.unwrap();
        assert_eq!(
            plain.get("/proof").await.unwrap().body(),
            "no proof".as_bytes()
        );
        let proving = plain.clone().proving(&key).unwrap();
        for _ in 0..2 {
            assert_eq!(
                proving.get("/proof").await.unwrap().body(),
                fingerprint.as_bytes()
            );
        }
        // Another connection's binding differs, so its proof won't verify here.
        let other = Client::connect(&ep, addr.clone(), alpn).await.unwrap();
        let mut req = anastro_iroh_transport::build(Method::GET, "/proof", None).unwrap();
        req.headers_mut().insert(
            anastro_iroh_transport::PROOF_HEADER,
            anastro_iroh_transport::prove(&key, &anastro_iroh_transport::Binding([0; 32]))
                .parse()
                .unwrap(),
        );
        assert_eq!(other.send(req).await.unwrap().body(), "bad".as_bytes());
    }
    router.shutdown().await.unwrap();
    forwarded.abort();
    std::fs::remove_dir_all(dir).unwrap();
}

/// One endpoint, two ALPNs: one served in process, one handed to another
/// process over a Unix socket. Both see the iroh peer.
#[tokio::test]
async fn forwarded_streams_carry_the_peer() {
    let dir = tempdir();
    let socket = dir.join("api.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let forwarded = tokio::spawn(serve_forwarded(
        listener,
        Router::new().route(
            "/whoami",
            get(|Extension(Peer(id)): Extension<Peer>| async move { format!("api {id}") }),
        ),
    ));

    let server = bind(SecretKey::generate(), &local()).await.unwrap();
    let addr = direct(&server);
    let router = serve(
        server,
        vec![
            (NODE_ALPN, Handler::Router(app())),
            (API_ALPN, Handler::Forward(socket)),
        ],
        None,
    );

    let key = SecretKey::generate();
    let id = key.public();
    let ep = bind(key, &local()).await.unwrap();
    let node = Client::connect(&ep, addr.clone(), NODE_ALPN).await.unwrap();
    let api = Client::connect(&ep, addr, API_ALPN).await.unwrap();
    for _ in 0..2 {
        assert_eq!(
            node.get("/whoami").await.unwrap().body(),
            id.to_string().as_bytes()
        );
        assert_eq!(
            api.get("/whoami").await.unwrap().body(),
            format!("api {id}").as_bytes()
        );
    }
    router.shutdown().await.unwrap();
    forwarded.abort();
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn role_guarded_forwarding_checks_every_stream() {
    let dir = tempdir();
    let socket = dir.join("role.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let forwarded = tokio::spawn(serve_forwarded(listener, app()));
    let friend = SecretKey::generate();
    let stranger = SecretKey::generate();
    let roles = Arc::new(Mutex::new(HashSet::from([friend.public()])));
    let allowed_roles = roles.clone();
    let allowed = Arc::new(move |id: &anastro_iroh_transport::EndpointId| {
        allowed_roles.lock().unwrap().contains(id)
    });

    let server = bind(SecretKey::generate(), &local()).await.unwrap();
    let addr = direct(&server);
    let router = serve(
        server,
        vec![(API_ALPN, Handler::ForwardAllowed(socket, allowed))],
        None,
    );
    let friend_ep = bind(friend.clone(), &local()).await.unwrap();
    let friend_client = Client::connect(&friend_ep, addr.clone(), API_ALPN)
        .await
        .unwrap();
    assert_eq!(
        friend_client.get("/whoami").await.unwrap().body(),
        friend.public().to_string().as_bytes()
    );

    let stranger_ep = bind(stranger, &local()).await.unwrap();
    let stranger_client = Client::connect(&stranger_ep, addr, API_ALPN).await.unwrap();
    assert!(stranger_client.get("/whoami").await.is_err());

    roles.lock().unwrap().clear();
    assert!(friend_client.get("/whoami").await.is_err());
    router.shutdown().await.unwrap();
    forwarded.abort();
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn checked_forwarding_reads_the_raw_head_before_hyper() {
    let dir = tempdir();
    let socket = dir.join("checked.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let forwarded = tokio::spawn(serve_forwarded_checked(listener, app(), |head| {
        !head.contains(&b'#')
    }));
    let peer = SecretKey::generate().public();

    let mut invalid = tokio::net::UnixStream::connect(&socket).await.unwrap();
    invalid
        .write_all(
            format!("{peer}\nGET /whoami#fragment HTTP/1.1\r\nhost: local\r\n\r\n").as_bytes(),
        )
        .await
        .unwrap();
    let mut response = Vec::new();
    invalid.read_to_end(&mut response).await.unwrap();
    assert!(response.starts_with(b"HTTP/1.1 400 Bad Request\r\n"));

    let mut valid = tokio::net::UnixStream::connect(&socket).await.unwrap();
    valid
        .write_all(format!("{peer}\nGET /whoami HTTP/1.1\r\nhost: local\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut response = Vec::new();
    valid.read_to_end(&mut response).await.unwrap();
    assert!(response.starts_with(b"HTTP/1.1 200 OK\r\n"));
    assert!(response.ends_with(peer.to_string().as_bytes()));

    forwarded.abort();
    std::fs::remove_dir_all(dir).unwrap();
}

/// A node pinned to its own relay is reachable by endpoint ID + relay URL alone
/// (no IP addresses), by enrolled clients that have no relays configured.
#[tokio::test]
async fn reachable_through_pinned_relay_by_enrolled_peers_only() {
    let node_key = SecretKey::generate();
    let friend = SecretKey::generate();
    let stranger = SecretKey::generate();

    let relay = Relay::spawn(
        "127.0.0.1:0".parse().unwrap(),
        Enrolled::fixed([node_key.public(), friend.public()]),
    )
    .await
    .unwrap();
    let url: RelayUrl = format!("http://{}", relay.http_addr().unwrap())
        .parse()
        .unwrap();

    let node_enrolled = Enrolled::fixed([friend.public(), stranger.public()]);
    let node = bind(
        node_key,
        &Options {
            relays: vec![url.clone()],
            enrolled: Some(node_enrolled.clone()),
            ..local()
        },
    )
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(10), node.online())
        .await
        .expect("node registers with its home relay");
    let addr = EndpointAddr::new(node.id()).with_relay_url(url);
    let router = serve(node, api(), Some(node_enrolled));

    assert_eq!(
        whoami(friend.clone(), &local(), addr.clone())
            .await
            .unwrap(),
        friend.public().to_string()
    );
    // Enrolled at the node but not at the relay: no path.
    assert!(whoami(stranger, &local(), addr).await.is_err());

    router.shutdown().await.unwrap();
    relay.shutdown().await.unwrap();
}

/// A relay lets in an endpoint that isn't enrolled when the token it presents
/// vouches for it: a host agent with its node's proof (§11.4).
#[tokio::test]
async fn relays_admit_vouched_for_endpoints() {
    let node_key = SecretKey::generate();
    let vouched = SecretKey::generate();
    let forger = SecretKey::generate();
    let vouched_id = vouched.public();
    let relay = Relay::spawn_vouched(
        "127.0.0.1:0".parse().unwrap(),
        Enrolled::fixed([node_key.public()]),
        Some(std::sync::Arc::new(move |id, token| {
            *id == vouched_id && token == "proof"
        })),
    )
    .await
    .unwrap();
    let url: RelayUrl = format!("http://{}", relay.http_addr().unwrap())
        .parse()
        .unwrap();
    let with_relay = Options {
        relays: vec![url.clone()],
        ..local()
    };
    let node = bind(node_key, &with_relay).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), node.online())
        .await
        .expect("node registers with its home relay");
    let addr = EndpointAddr::new(node.id()).with_relay_url(url);
    let router = serve(node, api(), None);

    let call = |key: SecretKey, token: Option<&str>| {
        let (opts, addr) = (with_relay.clone(), addr.clone());
        let token = token.map(str::to_owned);
        async move {
            let ep = match token {
                Some(t) => bind_vouched(key, &opts, t).await?,
                None => bind(key, &opts).await?,
            };
            let client =
                tokio::time::timeout(Duration::from_secs(5), Client::connect(&ep, addr, API_ALPN))
                    .await??;
            let resp = client.get("/whoami").await?;
            anyhow::Ok(String::from_utf8(resp.body().to_vec())?)
        }
    };
    assert_eq!(
        call(vouched.clone(), Some("proof")).await.unwrap(),
        vouched.public().to_string()
    );
    assert!(call(vouched, None).await.is_err(), "no token");
    assert!(call(forger, Some("proof")).await.is_err(), "not its proof");

    router.shutdown().await.unwrap();
    relay.shutdown().await.unwrap();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn keys_persist_and_damaged_keys_are_refused() {
    let dir = tempdir();
    let path = dir.join("iroh.key");
    let a = load_or_create_key(&path).unwrap();
    let b = load_or_create_key(&path).unwrap();
    assert_eq!(a.public(), b.public());
    assert!(!path.with_extension("tmp").exists());

    std::fs::write(&path, b"").unwrap();
    let err = load_or_create_key(&path).unwrap_err().to_string();
    assert!(err.contains("found 0"), "{err}");
    std::fs::remove_dir_all(dir).unwrap();
}

fn tempdir() -> std::path::PathBuf {
    // macOS exposes /var as a symlink; private-key paths deliberately reject
    // symlinked components, so tests use the temporary directory's real path.
    let dir = std::fs::canonicalize(std::env::temp_dir())
        .unwrap()
        .join(format!(
            "anastro-iroh-{}-{}",
            std::process::id(),
            SecretKey::generate().public().fmt_short()
        ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Removed hosts must lose an existing relay socket and fail the next relay
/// handshake with their old bootstrap proof, even before enrollment catches up.
#[tokio::test]
async fn removed_hosts_cannot_reconnect_with_old_proofs_and_admin_admission_restores_bootstrap() {
    use anastro_iroh_transport::{Denied, render_denied, write_atomic};
    use iroh::Watcher;
    use std::collections::HashSet;

    let path = tempdir().join("denied");
    let empty = || render_denied(&HashSet::new(), &HashSet::new());
    write_atomic(&path, empty().as_bytes(), 0o644).unwrap();
    let key = SecretKey::generate();
    let host = key.public();
    let (enroll, rx) = tokio::sync::watch::channel(std::sync::Arc::new(HashSet::new()));
    let relay = Relay::spawn_guarded(
        "127.0.0.1:0".parse().unwrap(),
        Enrolled::from_receiver(rx),
        Some(std::sync::Arc::new(move |id, token| {
            *id == host && token == "old-valid-proof"
        })),
        Some(Denied::watch_file(path.clone())),
    )
    .await
    .unwrap();
    let url: RelayUrl = format!("http://{}", relay.http_addr().unwrap())
        .parse()
        .unwrap();
    let opts = Options {
        relays: vec![url],
        ..local()
    };
    let ep = bind_vouched(key.clone(), &opts, "old-valid-proof".into())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), ep.online())
        .await
        .unwrap();
    // Simulate a still-enrolled snapshot on a recovering node. Denial must win.
    enroll.send_replace(std::sync::Arc::new(HashSet::from([host])));
    write_atomic(
        &path,
        render_denied(&HashSet::from([host]), &HashSet::new()).as_bytes(),
        0o644,
    )
    .unwrap();
    let denied = |ep: Endpoint| async move {
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                if ep
                    .home_relay_status()
                    .get()
                    .iter()
                    .any(|s| s.auth_denied_reason().is_some())
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("live relay connection closed and reconnection denied");
    };
    denied(ep.clone()).await;
    ep.close().await;
    let retry = bind_vouched(key, &opts, "old-valid-proof".into())
        .await
        .unwrap();
    denied(retry.clone()).await;
    enroll.send_replace(std::sync::Arc::new(HashSet::new()));
    // Explicit admission clears the tombstone; first registration needs proof again.
    write_atomic(&path, empty().as_bytes(), 0o644).unwrap();
    tokio::time::timeout(Duration::from_secs(20), retry.online())
        .await
        .unwrap();
    std::fs::remove_file(&path).unwrap();
    denied(retry.clone()).await;
    retry.close().await;
    relay.shutdown().await.unwrap();
}

#[tokio::test]
async fn sealed_node_recovery_survives_missing_denials_but_never_admits_host_proofs() {
    use anastro_iroh_transport::{Denied, render_denied, write_atomic};
    use std::collections::HashSet;
    let path = tempdir().join("denied");
    let key = SecretKey::generate();
    let recovery = key.public();
    let relay = Relay::spawn_guarded_with_recovery(
        "127.0.0.1:0".parse().unwrap(),
        Enrolled::fixed([]),
        Some(std::sync::Arc::new(|_, _| true)),
        Some(Denied::watch_file(path.clone())),
        Enrolled::fixed([recovery]),
    )
    .await
    .unwrap();
    let url: RelayUrl = format!("http://{}", relay.http_addr().unwrap())
        .parse()
        .unwrap();
    let opts = Options {
        relays: vec![url],
        ..local()
    };
    let node = bind(key, &opts).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), node.online())
        .await
        .expect("signed-config recovery endpoint remains reachable before Postgres starts");
    let host = bind_vouched(SecretKey::generate(), &opts, "valid-proof".into())
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(2), host.online())
            .await
            .is_err(),
        "a valid bootstrap proof cannot bypass missing denial state"
    );
    write_atomic(
        &path,
        render_denied(&HashSet::from([recovery]), &HashSet::new()).as_bytes(),
        0o644,
    )
    .unwrap();
    // A fresh endpoint denial takes precedence over static recovery trust.
    use iroh::Watcher;
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if node
                .home_relay_status()
                .get()
                .iter()
                .any(|s| s.auth_denied_reason().is_some())
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    host.close().await;
    node.close().await;
    relay.shutdown().await.unwrap();
    std::fs::remove_file(path).unwrap();
}
