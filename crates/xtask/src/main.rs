//! Repo tasks: `cargo xtask codegen [--check]`.
//! Regenerates committed artifacts (OpenAPI documents, Cedar policies, config JSON Schema); `--check` fails on drift (§5.3).

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("codegen") => codegen(args.iter().any(|a| a == "--check")),
        _ => bail!("usage: cargo xtask codegen [--check]"),
    }
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn codegen(check: bool) -> anyhow::Result<()> {
    let cluster = anastro_api::cluster_openapi();
    let (cluster_schema, cluster_policies) = anastro_api::policies_with_rules(
        &cluster,
        "api/openapi/cluster.json",
        anastro_api::auth::policy::CLUSTER_RULES,
    )?;
    let node = anastro_api::node_openapi();
    let (node_schema, node_policies) = anastro_api::policies(&node, "api/openapi/node.json")?;
    let dwfs = anastro_api::dwfs_openapi();
    let (dwfs_schema, dwfs_policies) = anastro_api::policies(&dwfs, "api/openapi/dwfs.json")?;
    let agent = anastro_api::agent_openapi();
    let (agent_schema, agent_policies) =
        anastro_api::policies(&agent, "api/openapi/host-agent.json")?;
    let maintenance = anastro_api::maintenance_openapi();
    let (maintenance_schema, maintenance_policies) =
        anastro_api::policies(&maintenance, "api/openapi/maintenance.json")?;

    let json = |mut v: serde_json::Value| -> anyhow::Result<String> {
        sort_extensions(&mut v);
        Ok(serde_json::to_string_pretty(&v)? + "\n")
    };
    let outputs = [
        (
            "api/openapi/cluster.json",
            json(serde_json::to_value(&cluster)?)?,
        ),
        ("api/policies/cluster.cedarschema", cluster_schema),
        ("api/policies/cluster.cedar", cluster_policies),
        ("api/openapi/node.json", json(serde_json::to_value(&node)?)?),
        ("api/policies/node.cedarschema", node_schema),
        ("api/policies/node.cedar", node_policies),
        (
            "api/openapi/maintenance.json",
            json(serde_json::to_value(&maintenance)?)?,
        ),
        ("api/policies/maintenance.cedarschema", maintenance_schema),
        ("api/policies/maintenance.cedar", maintenance_policies),
        ("api/openapi/dwfs.json", json(serde_json::to_value(&dwfs)?)?),
        ("api/policies/dwfs.cedarschema", dwfs_schema),
        ("api/policies/dwfs.cedar", dwfs_policies),
        (
            "api/openapi/host-agent.json",
            json(serde_json::to_value(&agent)?)?,
        ),
        ("api/policies/host-agent.cedarschema", agent_schema),
        ("api/policies/host-agent.cedar", agent_policies),
        (
            "schema/anastro.config.schema.json",
            json(anastro_config::json_schema())?,
        ),
        (
            "schema/anastro.node.schema.json",
            json(anastro_config::node_json_schema())?,
        ),
    ];

    let mut drift = Vec::new();
    for (rel, text) in outputs {
        let path = root().join(rel);
        let current = std::fs::read_to_string(&path).unwrap_or_default();
        if current == text {
            continue;
        }
        if check {
            drift.push(rel);
        } else {
            std::fs::create_dir_all(path.parent().unwrap())?;
            std::fs::write(&path, text).with_context(|| format!("writing {rel}"))?;
            println!("wrote {rel}");
        }
    }
    if !drift.is_empty() {
        bail!(
            "generated files are out of date: {}\nrun `cargo xtask codegen` and commit the result",
            drift.join(", ")
        );
    }
    Ok(())
}

/// utoipa keeps an operation's extensions in a `HashMap`, so one with two
/// (`x-roles` and `x-resource`) would come out in either order: sort each
/// object's `x-` keys among themselves, in the places they hold.
fn sort_extensions(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::Object(map) => {
            let entries: Vec<(String, serde_json::Value)> =
                std::mem::take(map).into_iter().collect();
            let mut ext: Vec<(String, serde_json::Value)> = entries
                .iter()
                .filter(|(k, _)| k.starts_with("x-"))
                .cloned()
                .collect();
            ext.sort_by(|a, b| a.0.cmp(&b.0));
            let mut ext = ext.into_iter();
            for (k, val) in entries {
                let (k, val) = if k.starts_with("x-") {
                    ext.next().expect("as many as taken")
                } else {
                    (k, val)
                };
                map.insert(k, val);
            }
            map.values_mut().for_each(sort_extensions);
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(sort_extensions),
        _ => {}
    }
}
