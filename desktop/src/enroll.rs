//! `anastro://enroll#<payload>`: the QR code a signed-in browser (Settings →
//! Devices) or `anastroctl account device connect-phone` shows to connect a phone
//! (§15.7), or an invite or recovery link (§18.3). The payload
//! (`anastroctl_lib::phone`) is a key and the nodes to reach, each by its
//! relay and direct addresses: a pairing key enrolled for ten minutes and only
//! to replace itself, or a link's key, which only redeems itself. The app keeps
//! the nodes as its client file, connects with the link's key once to enroll a
//! key it makes and keeps in the Keychain (`anastroctl_lib::enroll`), then
//! connects as itself.
//!
//! A desktop signs in the same way, from the start page: it swaps in
//! anastroctl's device key (beside the client file) and adds the cluster to
//! the client file. A link only proposes that there, for the person to
//! confirm, since any web page can open one.

#[cfg(desktop)]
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
    use anastroctl_lib::enroll;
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
    let info = crate::device_info();
    let swapped = async {
        let who = enroll::identify(&session).await?;
        enroll::sign_in(&session, &who, &own, &device_name(&info), &info, None).await
    }
    .await;
    session.close().await;
    if let Err(e) = swapped {
        let _ = crate::keychain::delete(crate::keychain::PENDING);
        return Err(e.context("signing this phone in with the code"));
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
    let name = add_context(&file, &context, &payload.nodes)?;
    anastroctl_lib::wellknown::pin(
        &file,
        &name,
        &payload.operator_keys,
        payload.hooks.as_deref(),
    )?;
    Ok(name)
}

#[cfg(desktop)]
async fn pair_device(
    reach: &Path,
    context: &str,
    link: anastro_iroh_transport::SecretKey,
    own: anastro_iroh_transport::SecretKey,
) -> anyhow::Result<()> {
    use anastro_api_types::WhoAmI;
    use anastroctl_lib::enroll;
    use anastroctl_lib::remote::{As, Session};

    let link = Session::open(reach, Some(context), As::Key(Box::new(link))).await?;
    let result = async {
        let who = enroll::identify(&link)
            .await
            .context("checking the sign-in link (is it more than ten minutes old, or used?)")?;
        let expected = match &who {
            WhoAmI::Enrollment { user, .. } => user.to_string(),
            WhoAmI::User { id, .. } => id.to_string(),
            _ => bail!("the cluster doesn't know the sign-in link"),
        };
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
            let info = crate::device_info();
            enroll::sign_in(&link, &who, &own, &device_name(&info), &info, None)
                .await
                .context("enrolling this computer's device key")?;
            enroll::admitted(&session, &expected)
                .await
                .context("connecting with this computer's device key")
        }
        .await;
        session.close().await;
        result
    }
    .await;
    link.close().await;
    result
}

/// How this device appears in the user's device list when a link enrolls it.
fn device_name(info: &anastro_api_types::DeviceInfo) -> String {
    info.hostname
        .clone()
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "Anastro app".into())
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

#[cfg(desktop)]
use anastroctl_lib::enroll::add_context;
use anastroctl_lib::enroll::write_private;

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
                            // A pairing key's device is `pairing:<key>`, as the gate names it.
                            let device = if peer == pairing_id {
                                format!("pairing:{peer}")
                            } else {
                                peer.to_string()
                            };
                            Json(match user {
                                Some(id) => json!({
                                    "kind": "user", "id": id, "name": "admin",
                                    "cluster_role": null, "device": device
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
}
