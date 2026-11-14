//! `anastro://enroll#<payload>`: the QR code a signed-in browser (Settings →
//! Devices) or `anastroctl account device connect-phone` shows to connect a phone
//! (§15.7). The payload (`anastroctl_lib::phone`) is a pairing key enrolled
//! for ten minutes and only to replace itself, and the nodes to reach, each
//! by its relay and direct addresses. The app keeps the nodes as
//! its client file, connects with the pairing key once to swap in a key it
//! makes and keeps in the Keychain, then connects as itself.
//!
//! A desktop signs in the same way, from the start page: it swaps in
//! anastroctl's device key (beside the client file) and adds the cluster to
//! the client file. A link only proposes that there, for the person to
//! confirm, since any web page can open one.

use std::path::Path;

use anastroctl_lib::phone::{Node, Payload};
use anyhow::{Context as _, bail};
use serde::Serialize;

#[derive(Serialize)]
struct ClientFile {
    current: String,
    contexts: std::collections::BTreeMap<String, ClientContext>,
}

#[derive(Serialize)]
struct ClientContext {
    nodes: Vec<Node>,
}

/// Sign in with the link's pairing key, then show its cluster.
pub fn take(app: &tauri::AppHandle, url: &tauri::Url) {
    let cluster = crate::cluster(app);
    cluster.show(crate::cluster::Status::Connecting);
    crate::show_start_page(app);
    let (app, url) = (app.clone(), url.clone());
    tauri::async_runtime::spawn(async move {
        match pair(&app, &url).await {
            Ok(context) => crate::use_context(&app, context),
            Err(e) => {
                cluster.show(crate::cluster::Status::Failed {
                    message: format!("signing in: {e:#}"),
                });
                crate::show_start_page(&app);
            }
        }
    });
}

/// The cluster a pairing link names, if it's one this app can use.
pub fn cluster_of(url: &tauri::Url) -> anyhow::Result<String> {
    Ok(payload(url)?.context)
}

fn payload(url: &tauri::Url) -> anyhow::Result<Payload> {
    if url.scheme() != anastroctl_lib::phone::SCHEME || url.host_str() != Some("enroll") {
        bail!("that isn't a sign-in link (anastro://enroll#…)");
    }
    Payload::parse(url.fragment().unwrap_or(""))
}

#[cfg(target_os = "ios")]
async fn pair(app: &tauri::AppHandle, url: &tauri::Url) -> anyhow::Result<String> {
    use anastro_iroh_transport::{Method, SecretKey};
    use anastroctl_lib::remote::{As, Session};

    let payload = payload(url)?;
    let pairing = payload.key()?;
    let file = crate::client_file(app)?;
    let context = payload.context.clone();
    let client = ClientFile {
        current: context.clone(),
        contexts: [(
            context.clone(),
            ClientContext {
                nodes: payload.nodes,
            },
        )]
        .into(),
    };
    write_private(&file, toml::to_string(&client)?.as_bytes())?;

    // Kept before the swap, since once the pairing key is spent it's the only
    // way in; but aside, so a spent or expired code leaves a working key be.
    let own = SecretKey::generate();
    crate::keychain::store(crate::keychain::PENDING, &own)?;
    let session = Session::open(&file, Some(&context), As::Key(Box::new(pairing))).await?;
    let swapped: anyhow::Result<serde_json::Value> = session
        .call(
            None,
            Method::POST,
            "/v1/auth/devices/replace",
            Some(&serde_json::json!({
                "endpoint_id": own.public().to_string(),
                "info": crate::device_info(),
            })),
        )
        .await;
    session.close().await;
    if let Err(e) = swapped {
        let _ = crate::keychain::delete(crate::keychain::PENDING);
        return Err(e.context(
            "swapping in this phone's own key (is the code more than ten minutes old, or used?)",
        ));
    }
    crate::keychain::store(crate::keychain::DEVICE, &own)?;
    crate::keychain::delete(crate::keychain::PENDING)?;

    // The nodes admit the new key within seconds of the swap.
    let session = Session::open(&file, Some(&context), As::Key(Box::new(own))).await?;
    let mut tries = 0;
    let admitted = loop {
        tries += 1;
        let who: anyhow::Result<serde_json::Value> = session
            .call(None, Method::GET, "/v1/auth/whoami", None)
            .await;
        match who {
            Ok(v) if v["kind"] == "user" => break Ok(()),
            _ if tries < 20 => tokio::time::sleep(std::time::Duration::from_millis(500)).await,
            Ok(v) => {
                break Err(anyhow::anyhow!(
                    "the cluster doesn't know this phone's key: {v}"
                ));
            }
            Err(e) => break Err(e),
        }
    };
    session.close().await;
    admitted.context("connecting with this phone's own key")?;
    Ok(context)
}

#[cfg(desktop)]
async fn pair(app: &tauri::AppHandle, url: &tauri::Url) -> anyhow::Result<String> {
    use anastroctl_lib::remote;
    use tauri::Manager as _;

    let payload = payload(url)?;
    let pairing = payload.key()?;
    let context = payload.context.clone();
    // The link's own nodes, not whatever the client file calls by that name.
    let reach = app.path().app_data_dir()?.join("pairing.toml");
    let client = ClientFile {
        current: context.clone(),
        contexts: [(
            context.clone(),
            ClientContext {
                nodes: payload.nodes.clone(),
            },
        )]
        .into(),
    };
    write_private(&reach, toml::to_string(&client)?.as_bytes())?;

    let file = crate::client_file(app)?;
    let own = remote::device_key(&file)?;
    let result = pair_device(&reach, &context, pairing, own).await;
    let _ = std::fs::remove_file(&reach);
    result?;
    add_context(&file, &context, &payload.nodes)
}

#[cfg(desktop)]
async fn pair_device(
    reach: &Path,
    context: &str,
    pairing: anastro_iroh_transport::SecretKey,
    own: anastro_iroh_transport::SecretKey,
) -> anyhow::Result<()> {
    use anastro_iroh_transport::Method;
    use anastroctl_lib::remote::{As, Session};

    let pairing = Session::open(reach, Some(context), As::Key(Box::new(pairing))).await?;
    let result = async {
        let expected = user_id(&pairing)
            .await
            .context("checking the sign-in link (is it more than ten minutes old, or used?)")?;
        let session = Session::open(reach, Some(context), As::Key(Box::new(own.clone()))).await?;
        let result = async {
            // Desktop and CLI share this key. It may already be enrolled, even
            // when the desktop has lost its selected context. Never rotate it
            // or silently open a different account from the link's.
            if let Ok(user) = user_id(&session).await {
                anyhow::ensure!(
                    user == expected,
                    "this computer is already signed in to a different account; \
                     use a sign-in link for that account"
                );
                return Ok(());
            }
            let swapped: anyhow::Result<serde_json::Value> = pairing
                .call(
                    None,
                    Method::POST,
                    "/v1/auth/devices/replace",
                    Some(&serde_json::json!({
                        "endpoint_id": own.public().to_string(),
                        "info": crate::device_info(),
                    })),
                )
                .await;
            swapped.context("swapping in this computer's device key")?;
            admitted(&session, &expected)
                .await
                .context("connecting with this computer's device key")
        }
        .await;
        session.close().await;
        result
    }
    .await;
    pairing.close().await;
    result
}

#[cfg(desktop)]
async fn user_id(session: &anastroctl_lib::remote::Session) -> anyhow::Result<String> {
    use anastro_api_types::WhoAmI;
    use anastro_iroh_transport::Method;
    match session
        .call(None, Method::GET, "/v1/auth/whoami", None)
        .await?
    {
        WhoAmI::User { id, .. } => Ok(id.to_string()),
        _ => bail!("the cluster doesn't know this key as a user"),
    }
}

/// Whether the nodes take the key the session holds, within seconds of the swap.
#[cfg(desktop)]
async fn admitted(session: &anastroctl_lib::remote::Session, expected: &str) -> anyhow::Result<()> {
    let mut tries = 0;
    loop {
        tries += 1;
        match user_id(session).await {
            Ok(user) if user == expected => return Ok(()),
            _ if tries < 20 => tokio::time::sleep(std::time::Duration::from_millis(500)).await,
            Ok(_) => bail!("this computer is signed in to a different account"),
            Err(e) => return Err(e),
        }
    }
}

/// The client file's name for the link's cluster: a context naming one of its
/// nodes already, or a new one appended under the link's name (`-2`, `-3`, …
/// if that's taken), made `current` if the file has none.
#[cfg(desktop)]
fn add_context(file: &Path, name: &str, nodes: &[Node]) -> anyhow::Result<String> {
    let text = match std::fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("reading {}", file.display())),
    };
    let doc: toml::Table =
        toml::from_str(&text).with_context(|| format!("parsing {}", file.display()))?;
    let contexts = doc.get("contexts").and_then(|c| c.as_table());
    let ids: Vec<&str> = nodes.iter().map(|n| n.node_id.as_str()).collect();
    for (k, v) in contexts.into_iter().flatten() {
        let known = v
            .get("nodes")
            .and_then(|n| n.as_array())
            .into_iter()
            .flatten()
            .filter_map(|n| n.get("node_id")?.as_str());
        if known.into_iter().any(|id| ids.contains(&id)) {
            return Ok(k.clone());
        }
    }
    let taken = |n: &str| contexts.is_some_and(|c| c.contains_key(n));
    let mut chosen = name.to_owned();
    let mut n = 2;
    while taken(&chosen) {
        chosen = format!("{name}-{n}");
        n += 1;
    }
    #[derive(Serialize)]
    struct Added<'a> {
        contexts: std::collections::BTreeMap<&'a str, ClientContext>,
    }
    let added = toml::to_string(&Added {
        contexts: [(
            chosen.as_str(),
            ClientContext {
                nodes: nodes.to_vec(),
            },
        )]
        .into(),
    })?;
    let mut out = String::new();
    if doc.get("current").is_none() {
        out.push_str(&format!(
            "current = {}\n",
            toml::Value::String(chosen.clone())
        ));
    }
    out.push_str(&text);
    if !text.is_empty() && !text.ends_with('\n') {
        out.push('\n');
    }
    if !text.is_empty() {
        out.push('\n');
    }
    out.push_str(&added);
    write_private(file, out.as_bytes())?;
    Ok(chosen)
}

fn write_private(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    use std::io::Write as _;
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt as _;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut f = options
        .open(&tmp)
        .with_context(|| format!("writing {}", tmp.display()))?;
    f.write_all(bytes)?;
    f.sync_all()?;
    std::fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(desktop)]
    #[tokio::test]
    async fn desktop_pairing_reuses_only_the_links_existing_account() {
        use std::sync::{Arc, Mutex};

        use anastro_iroh_transport::{API_ALPN, Handler, Options, Peer, SecretKey, bind, serve};
        use axum::{
            Extension, Json, Router,
            http::StatusCode,
            routing::{get, post},
        };
        use serde_json::json;

        const USER: &str = "00000000-0000-0000-0000-000000000001";
        const OTHER: &str = "00000000-0000-0000-0000-000000000002";
        // Existing CLI login, first login, another user's key, expired link,
        // and a key the server refuses to enroll, such as a revoked key.
        for (existing, valid_link, conflict, error, swaps) in [
            (Some(USER), true, false, None, 0),
            (None, true, false, None, 1),
            (Some(OTHER), true, false, Some("different account"), 0),
            (
                Some(USER),
                false,
                false,
                Some("checking the sign-in link"),
                0,
            ),
            (
                None,
                true,
                true,
                Some("409: that key is already enrolled"),
                1,
            ),
        ] {
            let pairing = SecretKey::generate();
            let own = SecretKey::generate();
            let pairing_id = pairing.public();
            let own_id = own.public();
            let state = Arc::new(Mutex::new((existing.map(str::to_owned), 0)));
            let who_state = state.clone();
            let swap_state = state.clone();
            let routes = Router::new()
                .route(
                    "/v1/auth/whoami",
                    get(move |Extension(Peer(peer)): Extension<Peer>| {
                        let state = who_state.clone();
                        async move {
                            let user = if peer == pairing_id && valid_link {
                                Some(USER.to_owned())
                            } else if peer == own_id {
                                state.lock().unwrap().0.clone()
                            } else {
                                None
                            };
                            Json(match user {
                                Some(id) => json!({
                                    "kind": "user", "id": id, "name": "admin",
                                    "cluster_role": null, "device": peer.to_string()
                                }),
                                None => json!({ "kind": "anonymous" }),
                            })
                        }
                    }),
                )
                .route(
                    "/v1/auth/devices/replace",
                    post(
                        move |Extension(Peer(peer)): Extension<Peer>,
                              Json(body): Json<serde_json::Value>| {
                            let state = swap_state.clone();
                            async move {
                                assert_eq!(peer, pairing_id);
                                assert!(valid_link);
                                assert_eq!(body["endpoint_id"], own_id.to_string());
                                let mut state = state.lock().unwrap();
                                state.1 += 1;
                                if state.0.is_some() || conflict {
                                    (
                                        StatusCode::CONFLICT,
                                        Json(json!({ "detail": "that key is already enrolled" })),
                                    )
                                } else {
                                    state.0 = Some(USER.to_owned());
                                    (StatusCode::OK, Json(json!({})))
                                }
                            }
                        },
                    ),
                );
            let endpoint = bind(
                SecretKey::generate(),
                &Options {
                    listen: Some("127.0.0.1:0".parse().unwrap()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            let node = Node {
                name: "cp1".into(),
                node_id: endpoint.id().to_string(),
                relay: None,
                addrs: vec![endpoint.bound_sockets()[0].to_string()],
            };
            let router = serve(endpoint, vec![(API_ALPN, Handler::Router(routes))], None);
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("config.toml");
            add_context(&file, "personal", &[node]).unwrap();
            let key_file = file.with_file_name("device.key");
            write_private(&key_file, &own.to_bytes()).unwrap();
            let result = pair_device(&file, "personal", pairing, own.clone()).await;
            router.shutdown().await.unwrap();
            match error {
                Some(message) => assert!(format!("{:#}", result.unwrap_err()).contains(message)),
                None => result.unwrap(),
            }
            assert_eq!(state.lock().unwrap().1, swaps);
            assert_eq!(std::fs::read(&key_file).unwrap(), own.to_bytes());
        }
    }

    fn node(id: &str) -> Node {
        Node {
            name: "cp1".into(),
            node_id: id.into(),
            relay: Some("https://r.example.com".into()),
            addrs: vec!["10.0.0.1:7444".into()],
        }
    }

    #[test]
    fn adds_a_cluster_to_the_client_file() {
        let dir = std::env::temp_dir().join(format!("anastro-enroll-{}", std::process::id()));
        let file = dir.join("config.toml");
        let _ = std::fs::remove_dir_all(&dir);

        // No file: the cluster, current.
        assert_eq!(add_context(&file, "home", &[node("aa")]).unwrap(), "home");
        let doc: toml::Table = toml::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(doc["current"].as_str(), Some("home"));
        assert_eq!(
            doc["contexts"]["home"]["nodes"][0]["node_id"].as_str(),
            Some("aa")
        );

        // The same cluster again: the context it has.
        assert_eq!(
            add_context(&file, "other", &[node("bb"), node("aa")]).unwrap(),
            "home"
        );

        // Another cluster by a name in use: a name of its own, and `current` left be.
        std::fs::write(
            &file,
            format!("# mine\n{}", std::fs::read_to_string(&file).unwrap()),
        )
        .unwrap();
        assert_eq!(add_context(&file, "home", &[node("cc")]).unwrap(), "home-2");
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("# mine"));
        let doc: toml::Table = toml::from_str(&text).unwrap();
        assert_eq!(doc["current"].as_str(), Some("home"));
        assert_eq!(
            doc["contexts"]["home-2"]["nodes"][0]["node_id"].as_str(),
            Some("cc")
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
