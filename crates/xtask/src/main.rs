//! Repo tasks: `cargo xtask codegen [--check]`.
//! Regenerates committed artifacts (OpenAPI documents, config JSON Schema); `--check` fails on drift (§5.3).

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
    let spec = anastro_api::cluster_openapi();
    let missing = anastro_api::operations_missing_roles(&spec);
    if !missing.is_empty() {
        bail!("operations without x-roles:\n  {}", missing.join("\n  "));
    }

    let outputs = [
        ("api/openapi/cluster.json", serde_json::to_value(&spec)?),
        (
            "schema/anastro.config.schema.json",
            anastro_config::json_schema(),
        ),
    ];

    let mut drift = Vec::new();
    for (rel, value) in outputs {
        let path = root().join(rel);
        let text = serde_json::to_string_pretty(&value)? + "\n";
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
