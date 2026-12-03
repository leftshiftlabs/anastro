//! `anastroctl cluster init`: a new config repo from the single-node example,
//! with this computer's operator key and age recipient filled in.

use std::path::Path;

use anyhow::{Context, bail};
use toml_edit::{Array, DocumentMut, Value};

const CLUSTER: &str = include_str!("../../../examples/single-node/anastro.toml");
const NODE: &str = include_str!("../../../examples/single-node/nodes/node1.toml");

pub struct Init<'a> {
    pub dir: &'a Path,
    pub name: Option<String>,
    pub node: String,
    pub cidr: Option<String>,
    pub operator_public: String,
    /// The operator key's ML-DSA-65 fingerprint: a new cluster takes hybrid
    /// signatures only (§4.4).
    pub operator_ml_dsa: String,
    pub recipient: String,
}

/// Writes `anastro.toml` and `nodes/<node>.toml` into `dir`, which must not
/// hold a config repo already.
pub fn write(init: Init) -> anyhow::Result<()> {
    let dir = init.dir;
    let cluster_file = dir.join("anastro.toml");
    let node_file = dir.join("nodes").join(format!("{}.toml", init.node));
    for f in [&cluster_file, &node_file] {
        if f.exists() {
            bail!("{} exists already", f.display());
        }
    }
    let name = match init.name {
        Some(n) => n,
        None => dir
            .canonicalize()
            .ok()
            .or_else(|| Some(dir.to_path_buf()))
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .context("name the cluster with --name")?,
    };

    let mut cluster: DocumentMut = CLUSTER.parse().expect("the example parses");
    set(&mut cluster, &["cluster", "name"], name.into());
    set(&mut cluster, &["cluster", "id"], cluster_id()?.into());
    set(
        &mut cluster,
        &["cluster", "control_plane"],
        array([&init.node]),
    );
    set(
        &mut cluster,
        &["cluster", "operator_keys"],
        array([&init.operator_public]),
    );
    let table = cluster["cluster"]
        .as_table_mut()
        .expect("the example has [cluster]");
    let mut pins = toml_edit::InlineTable::new();
    pins.insert(&init.operator_public, init.operator_ml_dsa.as_str().into());
    table.insert("ml_dsa_keys", toml_edit::value(pins));
    table.insert("signatures", toml_edit::value("hybrid"));
    if let Some(mut key) = table.key_mut("ml_dsa_keys") {
        key.leaf_decor_mut().set_prefix(
            "# Each operator key's ML-DSA-65 half, which signs beside it:\n\
             # `anastroctl cluster key operator --ml-dsa`.\n",
        );
    }
    set(
        &mut cluster,
        &["secrets", "recipients"],
        array([&init.recipient]),
    );
    if let Some(cidr) = init.cidr {
        set(&mut cluster, &["network", "private", "cidr"], cidr.into());
    }
    let mut node: DocumentMut = NODE.parse().expect("the example parses");
    set(&mut node, &["node", "name"], init.node.as_str().into());

    std::fs::create_dir_all(node_file.parent().unwrap())
        .with_context(|| format!("creating {}", dir.display()))?;
    std::fs::write(&cluster_file, cluster.to_string())?;
    std::fs::write(&node_file, node.to_string())?;
    Ok(())
}

/// Replaces a value the example has, keeping its comments.
fn set(doc: &mut DocumentMut, path: &[&str], mut new: Value) {
    let (key, tables) = path.split_last().unwrap();
    let mut table = doc.as_table_mut();
    for t in tables {
        table = table[t].as_table_mut().expect("the example has the table");
    }
    let old = table[key].as_value_mut().expect("the example has the key");
    *new.decor_mut() = old.decor().clone();
    *old = new;
}

fn array<'a>(items: impl IntoIterator<Item = &'a String>) -> Value {
    Value::Array(Array::from_iter(items.into_iter().map(String::as_str)))
}

/// A random ID: backups and workspaces live under it, so two clusters
/// sharing a bucket must not pick the same one.
fn cluster_id() -> anyhow::Result<String> {
    let mut bytes = [0u8; 5];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("random: {e}"))?;
    Ok(format!(
        "c_{}",
        data_encoding::BASE32_NOPAD.encode(&bytes).to_lowercase()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_a_repo_from_the_example() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("lab");
        write(Init {
            dir: &repo,
            name: None,
            node: "n1".into(),
            cidr: Some("10.1.2.0/24".into()),
            operator_public: "op-key".into(),
            operator_ml_dsa: "ab".repeat(32),
            recipient: "age1xyz".into(),
        })
        .unwrap();

        let cluster = std::fs::read_to_string(repo.join("anastro.toml")).unwrap();
        assert!(cluster.starts_with("#:schema https://anastro.dev/schema/"));
        let doc: toml::Table = cluster.parse().unwrap();
        assert_eq!(doc["cluster"]["name"].as_str(), Some("lab"));
        assert!(doc["cluster"]["id"].as_str().unwrap().starts_with("c_"));
        assert_eq!(doc["cluster"]["control_plane"][0].as_str(), Some("n1"));
        assert_eq!(doc["cluster"]["operator_keys"][0].as_str(), Some("op-key"));
        assert_eq!(
            doc["cluster"]["ml_dsa_keys"]["op-key"].as_str(),
            Some("ab".repeat(32).as_str())
        );
        assert_eq!(doc["cluster"]["signatures"].as_str(), Some("hybrid"));
        assert_eq!(doc["secrets"]["recipients"][0].as_str(), Some("age1xyz"));
        assert_eq!(
            doc["network"]["private"]["cidr"].as_str(),
            Some("10.1.2.0/24")
        );
        assert!(
            cluster.contains("# the LAN the node is on"),
            "comments are kept"
        );

        let node: toml::Table = std::fs::read_to_string(repo.join("nodes/n1.toml"))
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(node["node"]["name"].as_str(), Some("n1"));

        let again = write(Init {
            dir: &repo,
            name: None,
            node: "n1".into(),
            cidr: None,
            operator_public: "op-key".into(),
            operator_ml_dsa: "ab".repeat(32),
            recipient: "age1xyz".into(),
        });
        assert!(again.unwrap_err().to_string().contains("exists already"));
    }
}
