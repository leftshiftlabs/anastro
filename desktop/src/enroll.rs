//! `anastro://enroll#<payload>`: the QR code a signed-in browser shows to
//! connect a phone (Settings → Devices, §15.7). The payload, base64url JSON,
//! is a pairing key the browser made and enrolled, good for ten minutes and
//! only to replace itself, and the nodes to reach. The app keeps the nodes as
//! its client file, connects with the pairing key once to swap in a key it
//! makes and keeps in the Keychain, then connects as itself.
//!
//! A desktop signs in the same way, from the start page: it swaps in
//! anastroctl's device key (beside the client file) and adds the cluster to
//! the client file. A link only proposes that there, for the person to
//! confirm, since any web page can open one.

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

#[derive(Clone, Deserialize, Serialize)]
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
    if url.scheme() != "anastro" || url.host_str() != Some("enroll") {
        bail!("that isn't a sign-in link (anastro://enroll#…)");
    }
    Ok(parse(url.fragment().unwrap_or(""))?.context)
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

#[cfg(desktop)]
async fn pair(app: &tauri::AppHandle, url: &tauri::Url) -> anyhow::Result<String> {
    use anastro_iroh_transport::{Method, SecretKey};
    use anastroctl_lib::remote::{self, As, Session};
    use tauri::Manager as _;

    let payload = parse(url.fragment().unwrap_or(""))?;
    let seed: [u8; 32] = data_encoding::BASE64URL_NOPAD
        .decode(payload.key.as_bytes())
        .ok()
        .and_then(|k| k.try_into().ok())
        .context("the link's key isn't 32 bytes")?;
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
    let result = async {
        let pairing = SecretKey::from_bytes(&seed);
        let session = Session::open(&reach, Some(&context), As::Key(Box::new(pairing))).await?;
        let swapped: anyhow::Result<serde_json::Value> = session
            .call(
                None,
                Method::POST,
                "/v1/auth/devices/replace",
                Some(&serde_json::json!({ "endpoint_id": own.public().to_string() })),
            )
            .await;
        session.close().await;
        swapped.context(
            "swapping in this computer's device key (is the link more than ten minutes old, or used?)",
        )?;
        let session = Session::open(&reach, Some(&context), As::Key(Box::new(own.clone()))).await?;
        let admitted = admitted(&session).await;
        session.close().await;
        admitted.context("connecting with this computer's device key")
    }
    .await;
    let _ = std::fs::remove_file(&reach);
    result?;
    add_context(&file, &context, &payload.nodes)
}

/// Whether the nodes take the key the session holds, within seconds of the swap.
#[cfg(desktop)]
async fn admitted(session: &anastroctl_lib::remote::Session) -> anyhow::Result<()> {
    use anastro_iroh_transport::Method;
    let mut tries = 0;
    loop {
        tries += 1;
        let who: anyhow::Result<serde_json::Value> = session
            .call(None, Method::GET, "/v1/auth/whoami", None)
            .await;
        match who {
            Ok(v) if v["kind"] == "user" => return Ok(()),
            _ if tries < 20 => tokio::time::sleep(std::time::Duration::from_millis(500)).await,
            Ok(v) => bail!("the cluster doesn't know this key: {v}"),
            Err(e) => return Err(e),
        }
    }
}

/// The client file's name for the link's cluster: a context naming one of its
/// nodes already, or a new one appended under the link's name (`-2`, `-3`, …
/// if that's taken), made `current` if the file has none.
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

    fn node(id: &str) -> Node {
        Node {
            name: "cp1".into(),
            node_id: id.into(),
            relay: Some("https://r.example.com".into()),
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
