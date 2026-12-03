//! The cluster's signed `/.well-known/anastro` (§11.5), on the tunnel's hooks
//! hostname: how to reach its control plane, signed by an operator key. TLS
//! for that hostname ends at Cloudflare, so a client trusts a document only by
//! its signature, from a key it already pins (the client file's
//! `operator_keys`, which links carry), and never one older than the last it
//! took. A document lists the cluster's current operator keys, so a client
//! follows a rotation the way nodes do: the new list arrives signed by an old key.

use std::collections::BTreeMap;
use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use anastro_api_types::{PqSignature, SignedWellKnown, WellKnown};
use anastro_iroh_transport::{EndpointId, Signature};
use anyhow::{Context as _, bail, ensure};

/// `signed`, if one of `trusted` signed it, for `cluster_id` (when known),
/// and no older than `last`. A signer with a pinned ML-DSA key (`ml_dsa`, the
/// last document's `ml_dsa_keys`) must sign with it too.
pub fn verify(
    signed: &SignedWellKnown,
    trusted: &[String],
    ml_dsa: &BTreeMap<String, String>,
    cluster_id: Option<&str>,
    last: Option<i64>,
) -> anyhow::Result<WellKnown> {
    ensure!(
        trusted
            .iter()
            .any(|k| k.eq_ignore_ascii_case(&signed.signer)),
        "the well-known document is signed by {}, which isn't one of this cluster's operator keys",
        signed.signer
    );
    let key = EndpointId::from_str(&signed.signer).context("the document's signer")?;
    let signature = data_encoding::HEXLOWER_PERMISSIVE
        .decode(signed.signature.as_bytes())
        .ok()
        .and_then(|b| <[u8; Signature::LENGTH]>::try_from(b).ok())
        .map(|b| Signature::from_bytes(&b))
        .context("the document's signature: expected 64 bytes, hex")?;
    let message = anastro_config::apply::wellknown_message(signed.issued_at, &signed.document);
    key.verify(&message, &signature)
        .map_err(|_| anyhow::anyhow!("the well-known document's signature doesn't match"))?;
    let doc: WellKnown =
        serde_json::from_str(&signed.document).context("the well-known document")?;
    // The pins this client has, then the document's own: a key it says signs
    // with ML-DSA must have here.
    for keys in [ml_dsa, &doc.ml_dsa_keys] {
        anastro_config::MlDsaPolicy {
            keys: Some(keys),
            required: false,
        }
        .check(
            &signed.signer,
            signed.pq.as_ref().map(PqSignature::parts),
            &message,
        )
        .map_err(|e| anyhow::anyhow!("the well-known document: {e}"))?;
    }
    ensure!(
        doc.issued_at == signed.issued_at,
        "the well-known document's time doesn't match its signature's"
    );
    if let Some(id) = cluster_id {
        ensure!(
            doc.cluster_id == id,
            "the well-known document is for cluster {}, not {id}",
            doc.cluster_id
        );
    }
    if let Some(last) = last {
        ensure!(
            doc.issued_at >= last,
            "the well-known document was issued at {}, before the one this client has ({last})",
            doc.issued_at
        );
    }
    Ok(doc)
}

/// `https://<hooks>/.well-known/anastro`, unverified.
pub async fn fetch(hooks: &str) -> anyhow::Result<SignedWellKnown> {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let url = format!(
        "https://{}/.well-known/anastro",
        hooks.trim_end_matches('/')
    );
    let resp = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()?
        .get(&url)
        .send()
        .await
        .with_context(|| format!("fetching {url}"))?;
    if !resp.status().is_success() {
        bail!("{url}: {}", resp.status());
    }
    let bytes = resp.bytes().await?;
    ensure!(bytes.len() <= 1 << 20, "{url}: too large");
    serde_json::from_slice(&bytes).with_context(|| format!("{url}: not a well-known document"))
}

/// Write `doc` into the client file's `context`: its nodes (keeping direct
/// addresses for nodes it already had), the operator keys, the cluster and
/// the document's time. Comments and other contexts stay as they are.
pub fn write_context(file: &Path, context: &str, doc: &WellKnown) -> anyhow::Result<()> {
    let text = match std::fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("reading {}", file.display())),
    };
    let mut root: toml_edit::DocumentMut = text
        .parse()
        .with_context(|| format!("parsing {}", file.display()))?;
    if root.get("current").is_none() {
        root["current"] = toml_edit::value(context);
    }
    let contexts = root
        .entry("contexts")
        .or_insert_with(|| toml_edit::Item::Table(toml_edit::Table::new()))
        .as_table_mut()
        .context("contexts isn't a table")?;
    contexts.set_implicit(true);
    let ctx = contexts
        .entry(context)
        .or_insert_with(|| toml_edit::Item::Table(toml_edit::Table::new()))
        .as_table_mut()
        .with_context(|| format!("contexts.{context} isn't a table"))?;
    let old: Vec<(String, toml_edit::Value)> = ctx
        .get("nodes")
        .and_then(|n| n.as_array())
        .into_iter()
        .flatten()
        .filter_map(|n| {
            let t = n.as_inline_table()?;
            Some((
                t.get("node_id")?.as_str()?.to_owned(),
                t.get("addrs")?.clone(),
            ))
        })
        .collect();
    let mut nodes = toml_edit::Array::new();
    for n in &doc.nodes {
        let mut t = toml_edit::InlineTable::new();
        t.insert("name", n.name.as_str().into());
        t.insert("node_id", n.endpoint_id.as_str().into());
        if let Some(relay) = &n.relay_url {
            t.insert("relay", relay.as_str().into());
        }
        if let Some((_, addrs)) = old.iter().find(|(id, _)| *id == n.endpoint_id) {
            t.insert("addrs", addrs.clone());
        }
        nodes.push(t);
    }
    // The document names the control plane only: workers the context lists
    // stay, as they were.
    let named = |t: &toml_edit::InlineTable| {
        doc.nodes.iter().any(|n| {
            t.get("name").and_then(|v| v.as_str()) == Some(n.name.as_str())
                || t.get("node_id").and_then(|v| v.as_str()) == Some(n.endpoint_id.as_str())
        })
    };
    let kept: Vec<toml_edit::InlineTable> = ctx
        .get("nodes")
        .and_then(|n| n.as_array())
        .into_iter()
        .flatten()
        .filter_map(|n| n.as_inline_table())
        .filter(|t| !named(t))
        .cloned()
        .collect();
    for t in kept {
        nodes.push(t);
    }
    ctx["nodes"] = toml_edit::value(nodes);
    let mut keys = toml_edit::Array::new();
    for k in &doc.operator_keys {
        keys.push(k.as_str());
    }
    ctx["operator_keys"] = toml_edit::value(keys);
    if doc.ml_dsa_keys.is_empty() {
        ctx.remove("ml_dsa_keys");
    } else {
        let mut pins = toml_edit::InlineTable::new();
        for (k, v) in &doc.ml_dsa_keys {
            pins.insert(k, v.as_str().into());
        }
        ctx["ml_dsa_keys"] = toml_edit::value(pins);
    }
    ctx["cluster_id"] = toml_edit::value(doc.cluster_id.as_str());
    if let Some(h) = &doc.hooks_hostname {
        ctx["hooks"] = toml_edit::value(h.as_str());
    }
    ctx["wellknown_issued_at"] = toml_edit::value(doc.issued_at);
    crate::enroll::write_private(file, root.to_string().as_bytes())
}

/// Pin what a sign-in link carried into `context`: the cluster's operator
/// keys and hooks hostname, which a later refresh trusts. Nothing to do when
/// the link carried none, or the context already pins keys.
pub fn pin(
    file: &Path,
    context: &str,
    operator_keys: &[String],
    hooks: Option<&str>,
) -> anyhow::Result<()> {
    if operator_keys.is_empty() {
        return Ok(());
    }
    let text =
        std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?;
    let mut root: toml_edit::DocumentMut = text
        .parse()
        .with_context(|| format!("parsing {}", file.display()))?;
    let Some(ctx) = root
        .get_mut("contexts")
        .and_then(|c| c.get_mut(context))
        .and_then(|c| c.as_table_mut())
    else {
        return Ok(());
    };
    if ctx.contains_key("operator_keys") {
        return Ok(());
    }
    let mut keys = toml_edit::Array::new();
    for k in operator_keys {
        keys.push(k.as_str());
    }
    ctx["operator_keys"] = toml_edit::value(keys);
    if let Some(h) = hooks {
        ctx["hooks"] = toml_edit::value(h);
    }
    crate::enroll::write_private(file, root.to_string().as_bytes())
}

/// Bring `context` up to date from its cluster's well-known document, when it
/// has a hooks hostname and pinned operator keys. Whether it changed anything.
pub async fn refresh(file: &Path, context: &crate::remote::Context) -> anyhow::Result<bool> {
    let Some(hooks) = context.hooks.as_deref() else {
        return Ok(false);
    };
    if context.operator_keys.is_empty() {
        return Ok(false);
    }
    let signed = fetch(hooks).await?;
    let doc = verify(
        &signed,
        &context.operator_keys,
        &context.ml_dsa_keys,
        context.cluster_id.as_deref(),
        context.wellknown_issued_at,
    )?;
    if context.wellknown_issued_at == Some(doc.issued_at) {
        return Ok(false);
    }
    write_context(file, &context.name, &doc)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use anastro_api_types::WellKnownNode;
    use anastro_iroh_transport::SecretKey;

    fn signed(key: &SecretKey, issued_at: i64, keys: &[String]) -> SignedWellKnown {
        let doc = WellKnown {
            ml_dsa_keys: Default::default(),
            cluster_id: "c_1".into(),
            cluster_name: "prod".into(),
            nodes: vec![WellKnownNode {
                name: "cp1".into(),
                endpoint_id: SecretKey::generate().public().to_string(),
                relay_url: Some("https://relay-1.example.com".into()),
            }],
            hooks_hostname: Some("hooks.example.com".into()),
            operator_keys: keys.to_vec(),
            issued_at,
        };
        let document = serde_json::to_string(&doc).unwrap();
        let signature = key.sign(&anastro_config::apply::wellknown_message(
            issued_at, &document,
        ));
        SignedWellKnown {
            pq: None,
            document,
            issued_at,
            signer: key.public().to_string(),
            signature: data_encoding::HEXLOWER.encode(&signature.to_bytes()),
        }
    }

    #[test]
    fn documents_verify_only_from_pinned_keys_and_never_go_back() {
        let (k1, k2) = (SecretKey::generate(), SecretKey::generate());
        let pinned = vec![k1.public().to_string()];
        let none = BTreeMap::new();
        let s = signed(&k1, 100, &pinned);
        assert_eq!(
            verify(&s, &pinned, &none, Some("c_1"), Some(100))
                .unwrap()
                .issued_at,
            100
        );
        // Another key, another cluster, an older document: refused.
        assert!(verify(&signed(&k2, 200, &pinned), &pinned, &none, None, None).is_err());
        assert!(verify(&s, &pinned, &none, Some("c_2"), None).is_err());
        assert!(verify(&s, &pinned, &none, None, Some(101)).is_err());
        // A tampered document, or one whose time isn't the signed one.
        let mut t = s.clone();
        t.document = t.document.replace("relay-1", "relay-9");
        assert!(verify(&t, &pinned, &none, None, None).is_err());
        let mut t = s.clone();
        t.issued_at = 101;
        assert!(verify(&t, &pinned, &none, None, None).is_err());
        // A rotation: k1 signs a document listing k2, which a client then
        // trusts for the next one.
        let both = vec![k1.public().to_string(), k2.public().to_string()];
        let rotated = verify(&signed(&k1, 300, &both), &pinned, &none, None, Some(100)).unwrap();
        let next = signed(&k2, 400, &[k2.public().to_string()]);
        assert!(verify(&next, &pinned, &none, None, Some(300)).is_err());
        assert!(verify(&next, &rotated.operator_keys, &none, None, Some(300)).is_ok());
    }

    fn pq_sign(key: &SecretKey, message: &[u8]) -> PqSignature {
        let pq = anastro_pqsig::PqKey::from_ed25519_seed(&key.to_bytes());
        PqSignature {
            key: pq.public().to_base64(),
            signature: anastro_pqsig::encode_signature(&pq.sign(message)),
        }
    }

    #[test]
    fn a_pinned_ml_dsa_key_must_sign_the_next_document() {
        let k = SecretKey::generate();
        let pinned = vec![k.public().to_string()];
        let pins = BTreeMap::from([(
            k.public().to_string(),
            anastro_pqsig::PqKey::from_ed25519_seed(&k.to_bytes())
                .public()
                .fingerprint()
                .to_string(),
        )]);
        let classical = signed(&k, 100, &pinned);
        assert!(verify(&classical, &pinned, &BTreeMap::new(), None, None).is_ok());
        let err = verify(&classical, &pinned, &pins, None, None).unwrap_err();
        assert!(err.to_string().contains("ML-DSA"), "{err}");
        let mut hybrid = classical.clone();
        hybrid.pq = Some(pq_sign(
            &k,
            &anastro_config::apply::wellknown_message(100, &hybrid.document),
        ));
        assert!(verify(&hybrid, &pinned, &pins, None, None).is_ok());
        // Another key's ML-DSA half doesn't pass for the pinned one.
        let other = SecretKey::generate();
        hybrid.pq = Some(pq_sign(
            &other,
            &anastro_config::apply::wellknown_message(100, &hybrid.document),
        ));
        assert!(verify(&hybrid, &pinned, &pins, None, None).is_err());
        // A document that lists its own signer's ML-DSA key needs its half.
        let mut doc: WellKnown = serde_json::from_str(&classical.document).unwrap();
        doc.ml_dsa_keys = pins.clone();
        let document = serde_json::to_string(&doc).unwrap();
        let message = anastro_config::apply::wellknown_message(100, &document);
        let stripped = SignedWellKnown {
            pq: None,
            signature: data_encoding::HEXLOWER.encode(&k.sign(&message).to_bytes()),
            document,
            ..classical
        };
        assert!(verify(&stripped, &pinned, &BTreeMap::new(), None, None).is_err());
    }

    #[test]
    fn writing_a_context_keeps_the_rest_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        let k = SecretKey::generate();
        let doc: WellKnown =
            serde_json::from_str(&signed(&k, 7, &[k.public().to_string()]).document).unwrap();
        let id = &doc.nodes[0].endpoint_id;
        let worker = SecretKey::generate().public();
        std::fs::write(
            &file,
            format!(
                "# mine\ncurrent = \"prod\"\n[contexts.prod]\norg = \"acme\"\nnodes = [{{ name = \"cp1\", node_id = \"{id}\", addrs = [\"10.0.0.1:7444\"] }}, {{ name = \"w1\", node_id = \"{worker}\", relay = \"https://relay-1.example.com\", addrs = [\"10.0.0.9:7444\"] }}]\n[contexts.other]\nnodes = []\n"
            ),
        )
        .unwrap();
        write_context(&file, "prod", &doc).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.starts_with("# mine\n"), "{text}");
        let ctx = crate::remote::load_context(&file, Some("prod")).unwrap();
        assert_eq!(ctx.org.as_deref(), Some("acme"));
        assert_eq!(ctx.nodes[0].addrs.len(), 1, "direct addresses stay");
        // The document lists the control plane only: workers stay.
        let w1 = ctx
            .nodes
            .iter()
            .find(|n| n.name == "w1")
            .expect("the worker stays");
        assert_eq!(w1.node_id.to_string(), worker.to_string());
        assert_eq!(w1.addrs.len(), 1);
        assert_eq!(ctx.nodes.iter().filter(|n| n.name == "cp1").count(), 1);
        assert_eq!(
            ctx.nodes[0]
                .relay
                .as_ref()
                .map(ToString::to_string)
                .as_deref(),
            Some("https://relay-1.example.com/")
        );
        assert_eq!(ctx.operator_keys, [k.public().to_string()]);
        assert_eq!(ctx.hooks.as_deref(), Some("hooks.example.com"));
        assert_eq!(ctx.wellknown_issued_at, Some(7));
        assert!(crate::remote::load_context(&file, Some("other")).is_ok());
    }
}
