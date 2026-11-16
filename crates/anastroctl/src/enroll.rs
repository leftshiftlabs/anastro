//! Signing a device in with a link (§18.3): `anastro://enroll#<payload>`
//! (`phone::Payload`) carries a key and the nodes to reach. Either an invite's
//! or recovery link's key, which redeems itself for the device's own key, or a
//! pairing key (§15.7), which replaces itself with it. `anastroctl login
//! --enroll`, the desktop app and the phone app all sign in through here.

use std::path::Path;
use std::time::Duration;

use anastro_api_types::{DeviceInfo, WhoAmI};
use anastro_iroh_transport::{Method, SecretKey};
use anyhow::{Context as _, bail};
use serde::Serialize;
use serde_json::json;

use crate::phone::{Node, Payload};
use crate::remote::{NodeRef, Session};

/// How long a fresh link's key may take to reach every node: `apid` publishes
/// live links with the enrolled set, every two seconds (§11.4).
const ADMIT_WAIT: Duration = Duration::from_secs(10);

/// What a link signed the device in as.
#[derive(Debug, Clone)]
pub struct Signed {
    /// The user's ID, which the device's own key now is.
    pub user: String,
    /// `invite`, `recovery` or `pairing`.
    pub purpose: String,
}

/// A link's payload, from `anastro://enroll#…`.
pub fn parse(link: &str) -> anyhow::Result<Payload> {
    let fragment = link
        .trim()
        .strip_prefix(&format!("{}://enroll#", crate::phone::SCHEME))
        .context("that isn't a sign-in link (anastro://enroll#…)")?;
    Payload::parse(fragment)
}

/// The link's nodes, as a session reaches them.
pub fn nodes(payload: &Payload) -> anyhow::Result<Vec<NodeRef>> {
    payload
        .nodes
        .iter()
        .map(|n| {
            Ok(NodeRef {
                name: n.name.clone(),
                node_id: n.node_id.parse().context("a node's endpoint ID")?,
                relay: n
                    .relay
                    .as_deref()
                    .map(str::parse)
                    .transpose()
                    .context("a node's relay URL")?,
                addrs: n
                    .addrs
                    .iter()
                    .map(|a| a.parse())
                    .collect::<Result<_, _>>()
                    .context("a node's address")?,
            })
        })
        .collect()
}

/// What the link's key is, once a node admits it.
pub async fn identify(link: &Session) -> anyhow::Result<WhoAmI> {
    let deadline = tokio::time::Instant::now() + ADMIT_WAIT;
    loop {
        let who = link
            .call::<WhoAmI>(None, Method::GET, "/v1/auth/whoami", None)
            .await;
        match who {
            Ok(w @ (WhoAmI::Enrollment { .. } | WhoAmI::User { .. })) => return Ok(w),
            _ if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            Ok(_) => bail!("the link was used, has expired, or was withdrawn"),
            Err(e) => {
                return Err(e.context("the link was used, has expired, or was withdrawn"));
            }
        }
    }
}

/// Spend the link for `own`: an enrollment redeems itself (an invite's user,
/// named `user_name`, made now), a pairing key replaces itself.
pub async fn sign_in(
    link: &Session,
    who: &WhoAmI,
    own: &SecretKey,
    name: &str,
    info: &DeviceInfo,
    user_name: Option<&str>,
) -> anyhow::Result<Signed> {
    match who {
        WhoAmI::Enrollment { purpose, user, .. } => {
            let _: serde_json::Value = link
                .call(
                    None,
                    Method::POST,
                    "/v1/auth/enrollments/redeem",
                    Some(&json!({
                        "endpoint_id": own.public().to_string(),
                        "name": name,
                        "info": info,
                        "user_name": user_name,
                    })),
                )
                .await
                .context("redeeming the link")?;
            Ok(Signed {
                user: user.to_string(),
                purpose: purpose.clone(),
            })
        }
        WhoAmI::User { id, device, .. } if device.starts_with("pairing:") => {
            let _: serde_json::Value = link
                .call(
                    None,
                    Method::POST,
                    "/v1/auth/devices/replace",
                    Some(&json!({ "endpoint_id": own.public().to_string(), "info": info })),
                )
                .await
                .context("swapping in this device's key (is the code more than ten minutes old, or used?)")?;
            Ok(Signed {
                user: id.to_string(),
                purpose: "pairing".into(),
            })
        }
        _ => bail!("that link's key isn't an invite, a recovery link or a pairing code"),
    }
}

/// Wait until the nodes admit `session`'s key as `user`, within seconds of
/// the link being spent.
pub async fn admitted(session: &Session, user: &str) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + ADMIT_WAIT;
    loop {
        let who = session
            .call::<WhoAmI>(None, Method::GET, "/v1/auth/whoami", None)
            .await;
        match who {
            Ok(WhoAmI::User { id, .. }) if id.to_string() == user => return Ok(()),
            Ok(WhoAmI::User { .. }) => bail!("this device is signed in to a different account"),
            _ if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            Ok(_) => bail!("the cluster doesn't know this device's key yet"),
            Err(e) => return Err(e),
        }
    }
}

#[derive(Serialize)]
struct ClientContext {
    nodes: Vec<Node>,
}

/// The client file's name for the link's cluster: a context naming one of its
/// nodes already, or a new one appended under the link's name (`-2`, `-3`, …
/// if that's taken), made `current` if the file has none.
pub fn add_context(file: &Path, name: &str, nodes: &[Node]) -> anyhow::Result<String> {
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

pub fn write_private(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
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
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");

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
    }

    #[test]
    fn reads_a_link_and_its_nodes() {
        let key = SecretKey::generate();
        let id = SecretKey::generate().public().to_string();
        let link = Payload::new(
            &key,
            "home",
            vec![Node {
                name: "cp1".into(),
                node_id: id.clone(),
                relay: Some("https://relay.example.com/".into()),
                addrs: vec!["10.0.0.1:7444".into()],
            }],
        )
        .link();
        let payload = parse(&format!("  {link}\n")).unwrap();
        assert_eq!(payload.key().unwrap().public(), key.public());
        let nodes = nodes(&payload).unwrap();
        assert_eq!(nodes[0].node_id.to_string(), id);
        assert_eq!(nodes[0].addrs.len(), 1);
        assert!(parse("https://example.com/enroll#x").is_err());
    }
}
