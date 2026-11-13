//! `anastroctl cluster storage` (§12.4): checks a store from a node, and moves every
//! object of one store to another and the config onto it.

use anastro_api_types::storage::{StoreMigrate, StoreMigrateRequest, StoreTest};
use anastro_config::Repo;
use anastro_iroh_transport::Method;
use anyhow::{Context, bail};

use crate::remote::Session;

/// Run the store's checks on `node`. Fails if any check does.
pub async fn test(session: &Session, node: Option<&str>, store: &str) -> anyhow::Result<bool> {
    let t: StoreTest = session
        .call_node(
            node,
            Method::POST,
            &format!("/v1/storage/{store}/test"),
            None,
        )
        .await?;
    println!("storage.{} from {}:", t.store, t.node);
    for c in &t.checks {
        match &c.detail {
            Some(d) => println!("  {} {}: {d}", if c.ok { "ok" } else { "FAILED" }, c.name),
            None => println!("  {} {}", if c.ok { "ok" } else { "FAILED" }, c.name),
        }
    }
    Ok(t.checks.iter().all(|c| c.ok))
}

/// Copy `from`'s objects to `to` on `node`, then point every feature that
/// used `from` at `to` in the repo's `anastro.toml`, and mark `from`
/// read-only. The operator applies the config.
pub async fn migrate(
    session: &Session,
    repo: &Repo,
    node: Option<&str>,
    from: &str,
    to: &str,
) -> anyhow::Result<()> {
    let cfg = repo.cluster_config()?;
    for name in [from, to] {
        if !cfg.storage.contains_key(name) {
            bail!("anastro.toml has no [storage.{name}]");
        }
    }
    let body = serde_json::to_value(StoreMigrateRequest { to: to.into() })?;
    let m: StoreMigrate = session
        .call_node(
            node,
            Method::POST,
            &format!("/v1/storage/{from}/migrate"),
            Some(&body),
        )
        .await?;
    println!(
        "{}: copied {} objects ({} bytes) from storage.{} to storage.{}, {} already there; every one verified",
        m.node, m.copied, m.bytes, m.from, m.to, m.present
    );
    let path = repo.root.join("anastro.toml");
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let (text, switched) = switch(&text, from, to)?;
    std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
    for field in &switched {
        println!("{field} = \"{to}\"");
    }
    println!("storage.{from}.read_only = true");
    println!(
        "next: `anastroctl cluster apply`, then run this again to copy anything written to storage.{from} before the nodes took it"
    );
    Ok(())
}

/// The config with `backup.store`, `filesystem.store` and
/// `pidurable.payload_store` moved from `from` to `to`, and `from` marked
/// read-only; and which of them moved. Comments and layout are kept.
fn switch(text: &str, from: &str, to: &str) -> anyhow::Result<(String, Vec<String>)> {
    let mut doc: toml_edit::DocumentMut = text.parse().context("parsing anastro.toml")?;
    let mut switched = Vec::new();
    for (table, key) in [
        ("backup", "store"),
        ("filesystem", "store"),
        ("pidurable", "payload_store"),
    ] {
        if let Some(item) = doc.get_mut(table).and_then(|t| t.get_mut(key))
            && item.as_str() == Some(from)
        {
            *item = toml_edit::value(to);
            switched.push(format!("{table}.{key}"));
        }
    }
    let store = doc
        .get_mut("storage")
        .and_then(|s| s.get_mut(from))
        .and_then(|s| s.as_table_like_mut())
        .with_context(|| format!("anastro.toml has no [storage.{from}]"))?;
    store.insert("read_only", toml_edit::value(true));
    Ok((doc.to_string(), switched))
}

#[cfg(test)]
mod tests {
    #[test]
    fn switches_the_features_and_keeps_the_rest() {
        let text = "# repo\n[storage.workspaces]\nprovider = \"local\" # here\npath = \"/var/lib/anastro-objects/w\"\n\n[filesystem]\nenabled = true\nstore = \"workspaces\"\n\n[backup]\nstore = \"backups\"\n";
        let (out, switched) = super::switch(text, "workspaces", "workspaces-r2").unwrap();
        assert_eq!(switched, ["filesystem.store"]);
        assert!(out.contains("store = \"workspaces-r2\""), "{out}");
        assert!(out.contains("store = \"backups\""), "{out}");
        assert!(out.contains("provider = \"local\" # here"), "{out}");
        assert!(out.contains("read_only = true"), "{out}");
        let cfg: anastro_config::Config = toml::from_str(&format!(
            "[cluster]\nname = \"t\"\nid = \"c\"\ncontrol_plane = [\"a\"]\n{out}"
        ))
        .unwrap();
        assert!(cfg.storage["workspaces"].read_only);
    }
}
