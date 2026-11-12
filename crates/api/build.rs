//! Embeds the built web UI (§15.1) when `ANASTRO_UI_DIST` names it (an
//! absolute path to `web/dist`, as the Nix package sets). Without it the
//! binary has no UI of its own and `apid` serves one only with `--ui-dir`.
//!
//! With `ANASTRO_UI_DIST_RELATIVE` set (Bazel, docs/bazel.md) the generated
//! file names each UI file relative to `OUT_DIR`, not by an absolute path:
//! the two lie in the same tree in every sandbox, and the file, part of the
//! compile's inputs, names no sandbox.

use std::path::{Path, PathBuf};
use std::{env, fs};

fn main() {
    println!("cargo:rerun-if-env-changed=ANASTRO_UI_DIST");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let relative = env::var_os("ANASTRO_UI_DIST_RELATIVE").is_some();
    let mut files = Vec::new();
    if let Some(dist) = env::var_os("ANASTRO_UI_DIST").filter(|d| !d.is_empty()) {
        let dist = if relative {
            std::path::absolute(PathBuf::from(&dist))
        } else {
            fs::canonicalize(PathBuf::from(&dist))
        }
        .unwrap_or_else(|e| panic!("ANASTRO_UI_DIST={}: {e}", dist.display()));
        println!("cargo:rerun-if-changed={}", dist.display());
        walk(&dist, &dist, &mut files);
        assert!(
            files.iter().any(|(rel, _)| rel == "index.html"),
            "ANASTRO_UI_DIST={} has no index.html",
            dist.display()
        );
        files.sort();
    }
    let mut out = String::from("pub static FILES: &[(&str, &[u8])] = &[\n");
    for (rel, path) in &files {
        let path = if relative {
            relative_to(
                &std::path::absolute(&out_dir).expect("OUT_DIR"),
                Path::new(path),
            )
        } else {
            path.clone()
        };
        out += &format!("    ({rel:?}, include_bytes!({path:?})),\n");
    }
    out += "];\n";
    fs::write(out_dir.join("ui.rs"), out).expect("writing ui.rs");
}

fn walk(root: &Path, dir: &Path, files: &mut Vec<(String, String)>) {
    for entry in fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
        let path = entry.expect("directory entry").path();
        if path.is_dir() {
            walk(root, &path, files);
        } else {
            let rel = path.strip_prefix(root).expect("under the root");
            let rel = rel
                .components()
                .map(|c| c.as_os_str().to_str().expect("UTF-8 file names"))
                .collect::<Vec<_>>()
                .join("/");
            files.push((rel, path.to_str().expect("UTF-8 path").to_owned()));
        }
    }
}

/// `path` from `base`, both absolute: `..` for each of `base`'s components
/// past their common ones, then the rest of `path`.
fn relative_to(base: &Path, path: &Path) -> String {
    let (base, path): (Vec<_>, Vec<_>) = (base.components().collect(), path.components().collect());
    let common = base.iter().zip(&path).take_while(|(a, b)| a == b).count();
    let mut out = PathBuf::new();
    for _ in common..base.len() {
        out.push("..");
    }
    for c in &path[common..] {
        out.push(c);
    }
    out.to_str().expect("UTF-8 path").to_owned()
}
