//! `anastro://enroll#<payload>`: the QR code a signed-in browser shows to
//! connect a phone (Settings → Devices, §15.7). The payload, base64url JSON,
//! is a pairing key the browser made and enrolled, good for ten minutes and
//! only to replace itself, and the nodes to reach. The app keeps the nodes as
//! its client file, connects with the pairing key once to swap in a key it
//! makes and keeps in the Keychain, then connects as itself.
#![cfg_attr(not(target_os = "ios"), allow(dead_code))]

use std::path::Path;

use anyhow::{Context as _, bail};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
struct Payload {
    v: u32,
    /// The Ed25519 secret key, 32 bytes, base64url.
    key: String,
    /// What the client file calls the cluster.
    context: String,
    nodes: Vec<Node>,
}

#[derive(Deserialize, Serialize)]
struct Node {
    name: String,
    node_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    relay: Option<String>,
}

#[derive(Serialize)]
struct ClientFile {
    current: String,
    contexts: std::collections::BTreeMap<String, ClientContext>,
}

#[derive(Serialize)]
struct ClientContext {
    nodes: Vec<Node>,
}

#[cfg(target_os = "ios")]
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
                    message: format!("connecting this phone: {e:#}"),
                });
                crate::show_start_page(&app);
            }
        }
    });
}

#[cfg(target_os = "ios")]
async fn pair(app: &tauri::AppHandle, url: &tauri::Url) -> anyhow::Result<String> {
    use anastro_iroh_transport::{Method, SecretKey};
    use anastroctl_lib::remote::{As, Session};

    let payload = parse(url.fragment().unwrap_or(""))?;
    let seed: [u8; 32] = data_encoding::BASE64URL_NOPAD
        .decode(payload.key.as_bytes())
        .ok()
        .and_then(|k| k.try_into().ok())
        .context("the code's key isn't 32 bytes")?;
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
    let pairing = SecretKey::from_bytes(&seed);
    let session = Session::open(&file, Some(&context), As::Key(Box::new(pairing))).await?;
    let swapped: anyhow::Result<serde_json::Value> = session
        .call(
            None,
            Method::POST,
            "/v1/auth/devices/replace",
            Some(&serde_json::json!({ "endpoint_id": own.public().to_string() })),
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

fn parse(fragment: &str) -> anyhow::Result<Payload> {
    let json = data_encoding::BASE64URL_NOPAD
        .decode(fragment.as_bytes())
        .context("the code isn't base64url")?;
    let payload: Payload = serde_json::from_slice(&json).context("reading the code")?;
    if payload.v != 1 {
        bail!(
            "this code is from a newer Anastro (v{}); update the app",
            payload.v
        );
    }
    if payload.nodes.is_empty() {
        bail!("the code names no nodes");
    }
    if payload.context.is_empty() || payload.context.contains(['"', '\n']) {
        bail!("the code's cluster name isn't usable");
    }
    Ok(payload)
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

    fn encode(json: serde_json::Value) -> String {
        data_encoding::BASE64URL_NOPAD.encode(json.to_string().as_bytes())
    }

    #[test]
    fn reads_a_code() {
        let p = parse(&encode(serde_json::json!({
            "v": 1,
            "key": "a",
            "context": "home",
            "nodes": [{ "name": "cp1", "node_id": "ab", "relay": "https://r.example.com" }],
        })))
        .unwrap();
        assert_eq!((p.context.as_str(), p.nodes.len()), ("home", 1));
    }

    #[test]
    fn refuses_what_it_cant_use() {
        let code = |v: serde_json::Value| parse(&encode(v)).map(|_| ()).unwrap_err().to_string();
        assert!(
            code(serde_json::json!({ "v": 2, "key": "", "context": "x", "nodes": [] }))
                .contains("newer")
        );
        assert!(
            code(serde_json::json!({ "v": 1, "key": "", "context": "x", "nodes": [] }))
                .contains("no nodes")
        );
        assert!(parse("not base64!").is_err());
    }
}
