//! Host agents and the node's endpoint (§5.2, §11.4): `anastro/agent/1` is
//! reachable before enrollment, and `apid` reaches host agents through
//! `machined`'s endpoint.

use std::sync::Arc;
use std::time::Duration;

use anastro_iroh_transport::{
    AGENT_ALPN, API_ALPN, Client, Endpoint, EndpointAddr, Enrolled, HOST_ALPN, Handler,
    HttpAdmission, Method, Options, Peer, SecretKey, bind, build, dial, send_over, serve,
    serve_dial,
};
use axum::{Extension, Router, routing::get};
use http_body_util::BodyExt;

fn whoami() -> Router {
    Router::new().route(
        "/whoami",
        get(|Extension(Peer(id)): Extension<Peer>| async move { id.to_string() }),
    )
}

fn local(enrolled: Option<Enrolled>) -> Options {
    Options {
        listen: Some("127.0.0.1:0".parse().unwrap()),
        enrolled,
        ..Default::default()
    }
}

fn direct(ep: &Endpoint) -> EndpointAddr {
    EndpointAddr::new(ep.id()).with_ip_addr(ep.bound_sockets()[0])
}

async fn call(ep: &Endpoint, addr: EndpointAddr, alpn: &[u8]) -> anyhow::Result<String> {
    let client =
        tokio::time::timeout(Duration::from_secs(5), Client::connect(ep, addr, alpn)).await??;
    let resp = client.get("/whoami").await?;
    anyhow::ensure!(resp.status() == 200, "status {}", resp.status());
    Ok(String::from_utf8(resp.body().to_vec())?)
}

#[tokio::test]
async fn unenrolled_host_agents_reach_agent1_only() {
    let enrolled = Enrolled::fixed([]);
    let node = bind(SecretKey::generate(), &local(Some(enrolled.clone())))
        .await
        .unwrap();
    let addr = direct(&node);
    let router = serve(
        node,
        vec![
            (API_ALPN, Handler::Router(whoami())),
            (AGENT_ALPN, Handler::Router(whoami())),
        ],
        Some(enrolled),
    );
    let stranger = SecretKey::generate();
    let ep = bind(stranger.clone(), &local(None)).await.unwrap();
    assert_eq!(
        call(&ep, addr.clone(), AGENT_ALPN).await.unwrap(),
        stranger.public().to_string()
    );
    assert!(call(&ep, addr, API_ALPN).await.is_err());
    router.shutdown().await.unwrap();
}

#[tokio::test]
async fn admitted_alpns_turn_streams_away_past_their_budget() {
    let node = bind(SecretKey::generate(), &local(Some(Enrolled::fixed([]))))
        .await
        .unwrap();
    let addr = direct(&node);
    let budget = Arc::new(tokio::sync::Semaphore::new(1));
    let admission = HttpAdmission::new(
        budget.clone(),
        Duration::from_secs(5),
        Duration::from_secs(5),
        |_| true,
    );
    let router = serve(
        node,
        vec![(AGENT_ALPN, Handler::Admitted(whoami(), admission))],
        Some(Enrolled::fixed([])),
    );
    let ep = bind(SecretKey::generate(), &local(None)).await.unwrap();
    let held = budget.clone().acquire_owned().await.unwrap();
    assert!(call(&ep, addr.clone(), AGENT_ALPN).await.is_err());
    drop(held);
    assert_eq!(
        call(&ep, addr, AGENT_ALPN).await.unwrap(),
        ep.id().to_string()
    );
    router.shutdown().await.unwrap();
}

#[tokio::test]
async fn apid_dials_host_agents_through_the_node() {
    let node_key = SecretKey::generate();
    let node = bind(node_key.clone(), &local(None)).await.unwrap();
    // The host agent takes anastro/host/1 from the control plane only.
    let host = bind(
        SecretKey::generate(),
        &local(Some(Enrolled::fixed([node_key.public()]))),
    )
    .await
    .unwrap();
    let host_id = host.id();
    let host_addr = host.bound_sockets()[0];
    let host_router = serve(
        host,
        vec![(HOST_ALPN, Handler::Router(whoami()))],
        Some(Enrolled::fixed([node_key.public()])),
    );

    let dir = std::env::temp_dir().join(format!("anastro-dial-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let socket = dir.join("host-dial.sock");
    std::fs::remove_file(&socket).ok();
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let dialer = tokio::spawn(serve_dial(
        listener,
        node.clone(),
        HOST_ALPN,
        Arc::new(move |id| *id == host_id),
    ));

    for _ in 0..2 {
        let stream = dial(&socket, host_id, &[host_addr]).await.unwrap();
        let resp = send_over(stream, build(Method::GET, "/whoami", None).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(
            body,
            node_key.public().to_string().as_bytes(),
            "as the node"
        );
    }
    let other = SecretKey::generate().public();
    let err = dial(&socket, other, &[]).await.unwrap_err();
    assert!(err.to_string().contains("may not be dialed"), "{err}");

    dialer.abort();
    host_router.shutdown().await.unwrap();
    node.close().await;
    std::fs::remove_dir_all(dir).ok();
}
