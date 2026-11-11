//! The MCP client and its OAuth flow against the fake MCP and authorization
//! servers (§19.9).

use anastro_integrations::mcp::fake::{Auth, FakeMcp};
use anastro_integrations::mcp::oauth::{self, OAuthError};
use anastro_integrations::mcp::reach::Reach;
use anastro_integrations::mcp::{McpClient, McpError};
use serde_json::json;

fn tls() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

#[tokio::test]
async fn lists_and_calls_tools_without_auth() {
    let fake = FakeMcp::start(Auth::None).await;
    tls();
    let client = McpClient::new(Reach::anywhere());
    let mut s = client.connect(&fake.mcp_url(), None).await.unwrap();
    assert_eq!(s.info.name.as_deref(), Some("fake-mcp"));
    assert_eq!(s.info.protocol_version, "2025-06-18");
    let tools = s.list_tools().await.unwrap();
    assert_eq!(
        tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
        ["echo", "whoami"]
    );
    assert_eq!(tools[0].input_schema["required"], json!(["text"]));
    let r = s.call_tool("echo", json!({ "text": "hi" })).await.unwrap();
    assert_eq!(r["content"][0]["text"], "hi");
    s.close().await;
}

#[tokio::test]
async fn header_auth() {
    let fake = FakeMcp::start(Auth::Header("Bearer k1".into())).await;
    tls();
    let client = McpClient::new(Reach::anywhere());
    assert!(matches!(
        client.connect(&fake.mcp_url(), None).await.err(),
        Some(McpError::Unauthorized {
            resource_metadata: None,
            ..
        })
    ));
    let mut s = client
        .connect(&fake.mcp_url(), Some(("Authorization", "Bearer k1")))
        .await
        .unwrap();
    assert_eq!(s.list_tools().await.unwrap().len(), 2);
}

#[tokio::test]
async fn oauth_discovery_registration_code_and_refresh() {
    let fake = FakeMcp::start(Auth::OAuth).await;
    tls();
    let client = McpClient::new(Reach::anywhere());
    let Err(McpError::Unauthorized {
        resource_metadata,
        scope,
    }) = client.connect(&fake.mcp_url(), None).await
    else {
        panic!("wanted a 401");
    };
    let d = client
        .discover(
            &fake.mcp_url(),
            resource_metadata.as_deref(),
            scope.as_deref(),
        )
        .await
        .unwrap();
    assert_eq!(d.resource, fake.mcp_url());
    assert_eq!(d.scope.as_deref(), Some("read"));
    assert_eq!(d.server.issuer, format!("{}/as", fake.url));
    // Without the 401's hint, the well-known path finds the same.
    assert_eq!(
        client
            .discover(&fake.mcp_url(), None, None)
            .await
            .unwrap()
            .server,
        d.server
    );

    let redirect = "http://localhost:7480/v1/mcp/oauth/callback";
    let c = client.register(&d.server, redirect).await.unwrap();
    assert_eq!(c.auth_method, "none");
    let pkce = oauth::pkce();
    let url = oauth::authorize_url(
        &d.server,
        &c.client_id,
        redirect,
        "st",
        &pkce.challenge,
        &d.resource,
        d.scope.as_deref(),
    )
    .unwrap();
    let res = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
        .get(&url)
        .send()
        .await
        .unwrap();
    let to = res.headers()["location"].to_str().unwrap().to_owned();
    let back = reqwest::Url::parse(&to).unwrap();
    let q: std::collections::HashMap<_, _> = back.query_pairs().into_owned().collect();
    assert_eq!(q["state"], "st");
    assert!(matches!(
        client
            .exchange(
                &d.server.token_endpoint,
                &c,
                &q["code"],
                "wrong",
                redirect,
                &d.resource
            )
            .await,
        Err(OAuthError::Rejected(_))
    ));
    // A code is single-use, even after a wrong verifier.
    let url2 = url.replace("state=st", "state=st2");
    let res = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
        .get(&url2)
        .send()
        .await
        .unwrap();
    let back = reqwest::Url::parse(res.headers()["location"].to_str().unwrap()).unwrap();
    let q: std::collections::HashMap<_, _> = back.query_pairs().into_owned().collect();
    let t = client
        .exchange(
            &d.server.token_endpoint,
            &c,
            &q["code"],
            &pkce.verifier,
            redirect,
            &d.resource,
        )
        .await
        .unwrap();
    assert_eq!(t.expires_in, Some(3600));
    let bearer = format!("Bearer {}", t.access_token);
    let mut s = client
        .connect(&fake.mcp_url(), Some(("Authorization", &bearer)))
        .await
        .unwrap();
    let r = s.call_tool("whoami", json!({})).await.unwrap();
    assert_eq!(r["structuredContent"]["subject"], "someone");

    let t2 = client
        .refresh(
            &d.server.token_endpoint,
            &c,
            t.refresh_token.as_deref().unwrap(),
            &d.resource,
        )
        .await
        .unwrap();
    assert_ne!(t2.access_token, t.access_token);
    // Refresh tokens rotate.
    assert!(matches!(
        client
            .refresh(
                &d.server.token_endpoint,
                &c,
                t.refresh_token.as_deref().unwrap(),
                &d.resource
            )
            .await,
        Err(OAuthError::Rejected(e)) if e.contains("invalid_grant")
    ));
}

#[tokio::test]
async fn refuses_internal_servers_and_the_urls_they_advertise() {
    let fake = FakeMcp::start(Auth::None).await;
    tls();
    let client = McpClient::new(Reach::public(Vec::new()));
    let Err(McpError::Unreachable(why)) = client.connect(&fake.mcp_url(), None).await else {
        panic!("connected to {}", fake.mcp_url());
    };
    assert!(why.contains("internal address"), "{why}");
    let named = fake.mcp_url().replace("127.0.0.1", "localhost");
    let Err(McpError::Unreachable(why)) = client.connect(&named, None).await else {
        panic!("connected to {named}");
    };
    assert!(
        why.contains("localhost resolves to an internal address"),
        "{why}"
    );
    // The metadata a server points at is checked before it's fetched.
    let err = client
        .discover(
            "https://1.1.1.1/mcp",
            Some("http://169.254.169.254/latest/meta-data"),
            None,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&err, OAuthError::Unreachable { detail, .. } if detail.contains("internal address")),
        "{err}"
    );
}
