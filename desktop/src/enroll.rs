//! `anastro://enroll#<payload>`: the QR code a signed-in browser shows to
//! connect a phone (Settings → Devices). The payload, base64url JSON, is the
//! key the browser made and enrolled for the phone, and the nodes to reach:
//! the app keeps them as its device key and client file, then connects.

use std::path::Path;

use anyhow::{Context as _, bail};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Url};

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

pub fn take(app: &AppHandle, url: &Url) {
    match save(app, url) {
        Ok(context) => crate::use_context(app, context),
        Err(e) => {
            crate::cluster(app).fail(format!("connecting this phone: {e:#}"));
            crate::show_start_page(app);
        }
    }
}

fn save(app: &AppHandle, url: &Url) -> anyhow::Result<String> {
    let payload = parse(url.fragment().unwrap_or(""))?;
    let file = crate::client_file(app)?;
    let key = data_encoding::BASE64URL_NOPAD
        .decode(payload.key.as_bytes())
        .ok()
        .filter(|k| k.len() == 32)
        .context("the code's key isn't 32 bytes")?;
    write_private(&file.with_file_name("device.key"), &key)?;
    let client = ClientFile {
        current: payload.context.clone(),
        contexts: [(
            payload.context.clone(),
            ClientContext {
                nodes: payload.nodes,
            },
        )]
        .into(),
    };
    write_private(&file, toml::to_string(&client)?.as_bytes())?;
    Ok(payload.context)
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
