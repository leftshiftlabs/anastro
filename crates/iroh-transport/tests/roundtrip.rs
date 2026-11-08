use std::time::Duration;

use anastro_iroh_transport::{
    API_ALPN, Client, Endpoint, EndpointAddr, Enrolled, Handler, NODE_ALPN, Options, Peer, Relay,
    RelayUrl, SecretKey, bind, bind_vouched, load_or_create_key, serve, serve_forwarded,
};
use axum::{Extension, Router, routing::get};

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
    let dir = std::env::temp_dir().join(format!(
        "anastro-iroh-{}-{}",
        std::process::id(),
        SecretKey::generate().public().fmt_short()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
