//! `.dwfs.toml` and layer rules (§13.5).
//!
//! Which layer a new inode goes to is decided by its path at create and
//! rename time, in this order:
//!
//! 1. Platform junk (`.DS_Store`, `.nfsXXXX`, `._*`, …): local, always.
//! 2. `[[secret]] path`s: local, always.
//! 3. `[exclude] add`: local.
//! 4. Platform defaults (`node_modules/`, `target/`, …): local unless
//!    `[exclude] include` re-includes them.
//! 5. Everything else: shared.
//!
//! Everything under a local directory is local. `.dwfs.toml` in the root is
//! always shared, and `.dwfs/` in the root (the runner's notes on the local
//! layer) always local. Patterns are gitignore-like: a trailing `/` matches only
//! directories, a pattern without `/` matches a name at any depth, one with a
//! `/` is relative to the workspace root, and `*` doesn't cross `/`.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

pub const FILE_NAME: &[u8] = b".dwfs.toml";
/// `.dwfs/` in the root: what the runner keeps beside the local layer it
/// describes (which `[[rebuild]]` hooks ran for which lockfiles), so local
/// always, and gone with it.
pub const RUNNER_DIR: &[u8] = b".dwfs";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceConfig {
    pub format: u32,
    #[serde(default)]
    pub exclude: Exclude,
    #[serde(default)]
    pub rebuild: Vec<Rebuild>,
    #[serde(default)]
    pub secret: Vec<Secret>,
    #[serde(default)]
    pub service: Vec<Service>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Exclude {
    #[serde(default)]
    pub add: Vec<String>,
    #[serde(default)]
    pub include: Vec<String>,
}

/// Runs on resume and after rollback if any `when` file changed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rebuild {
    pub name: String,
    #[serde(default)]
    pub when: Vec<String>,
    pub run: String,
    #[serde(default)]
    pub timeout: Option<String>,
}

/// A secret the code needs; the project binds the name (§19.5).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Secret {
    pub name: String,
    #[serde(default)]
    pub env: Option<String>,
    /// Written into the local layer, never snapshotted.
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
}

/// Restarted on resume, move and rollback.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Service {
    pub name: String,
    pub run: String,
    #[serde(default)]
    pub ready: Option<Ready>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ready {
    #[serde(default)]
    pub tcp: Option<u16>,
    #[serde(default)]
    pub http: Option<String>,
}

impl WorkspaceConfig {
    pub fn parse(s: &str) -> Result<Self> {
        let c: WorkspaceConfig =
            toml::from_str(s).map_err(|e| Error::Other(format!(".dwfs.toml: {e}")))?;
        if c.format != 1 {
            return Err(Error::Other(format!(
                ".dwfs.toml: unsupported format {}",
                c.format
            )));
        }
        Ok(c)
    }
}

const JUNK_NAMES: &[&str] = &[
    ".DS_Store",
    ".Spotlight-V100",
    ".Trashes",
    ".fseventsd",
    ".TemporaryItems",
];
const JUNK_PREFIXES: &[&str] = &[".nfs", "._"];
const DEFAULTS: &[&str] = &[
    "node_modules/",
    ".venv/",
    "venv/",
    "__pycache__/",
    "target/",
    ".next/",
    ".turbo/",
    "dist/",
    "build/",
    ".gradle/",
    "DerivedData/",
];

struct Patterns {
    any: GlobSet,
    dirs: GlobSet,
}

impl Patterns {
    fn new<'a>(pats: impl IntoIterator<Item = &'a str>) -> Result<Self> {
        let (mut any, mut dirs) = (GlobSetBuilder::new(), GlobSetBuilder::new());
        for p in pats {
            let (p, dir_only) = match p.strip_suffix('/') {
                Some(p) => (p, true),
                None => (p, false),
            };
            let glob = match p.strip_prefix('/') {
                Some(p) => p.to_owned(),
                None if p.contains('/') => p.to_owned(),
                None => format!("**/{p}"),
            };
            let g = GlobBuilder::new(&glob)
                .literal_separator(true)
                .build()
                .map_err(|e| Error::Other(format!(".dwfs.toml pattern {p:?}: {e}")))?;
            if dir_only { &mut dirs } else { &mut any }.add(g);
        }
        let build = |b: GlobSetBuilder| b.build().map_err(|e| Error::Other(e.to_string()));
        Ok(Self {
            any: build(any)?,
            dirs: build(dirs)?,
        })
    }

    fn matches(&self, path: &Path, is_dir: bool) -> bool {
        self.any.is_match(path) || (is_dir && self.dirs.is_match(path))
    }
}

/// Compiled layer rules for one workspace.
pub struct Rules {
    add: Patterns,
    include: Patterns,
    defaults: Patterns,
    secrets: Vec<Vec<u8>>,
}

impl Default for Rules {
    fn default() -> Self {
        Self::new(&WorkspaceConfig::default()).expect("the built-in patterns compile")
    }
}

impl Rules {
    pub fn new(cfg: &WorkspaceConfig) -> Result<Self> {
        Ok(Self {
            add: Patterns::new(cfg.exclude.add.iter().map(String::as_str))?,
            include: Patterns::new(cfg.exclude.include.iter().map(String::as_str))?,
            defaults: Patterns::new(DEFAULTS.iter().copied())?,
            secrets: cfg
                .secret
                .iter()
                .filter_map(|s| s.path.as_deref())
                .map(|p| p.trim_start_matches('/').as_bytes().to_vec())
                .collect(),
        })
    }

    /// Whether a new entry at `path` (relative to the root, `/`-separated) is
    /// local. Callers handle inheritance from a local parent.
    pub fn is_local(&self, path: &[u8], is_dir: bool) -> bool {
        if path == FILE_NAME {
            return false;
        }
        if path == RUNNER_DIR {
            return true;
        }
        let name = path.rsplit(|&b| b == b'/').next().unwrap_or(path);
        if JUNK_NAMES.iter().any(|j| name == j.as_bytes())
            || JUNK_PREFIXES.iter().any(|p| name.starts_with(p.as_bytes()))
        {
            return true;
        }
        if self.secrets.iter().any(|s| s == path) {
            return true;
        }
        let p = Path::new(OsStr::from_bytes(path));
        if self.add.matches(p, is_dir) {
            return true;
        }
        self.defaults.matches(p, is_dir) && !self.include.matches(p, is_dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPEC_EXAMPLE: &str = r#"
format = 1

[exclude]
add     = ["coverage/", "*.log"]
include = ["dist/"]

[[rebuild]]
name    = "deps"
when    = ["package-lock.json", "pnpm-lock.yaml"]
run     = "pnpm install --frozen-lockfile"
timeout = "10m"

[[secret]]
name = "STRIPE_KEY"
env  = "STRIPE_KEY"

[[secret]]
name = "app-env"
path = ".env"
mode = "0600"

[[service]]
name  = "web"
run   = "pnpm dev"
ready = { tcp = 3000 }
"#;

    #[test]
    fn spec_example() {
        let c = WorkspaceConfig::parse(SPEC_EXAMPLE).unwrap();
        assert_eq!(c.rebuild[0].when.len(), 2);
        assert_eq!(c.service[0].ready.as_ref().unwrap().tcp, Some(3000));
        let r = Rules::new(&c).unwrap();
        assert!(r.is_local(b".DS_Store", false));
        assert!(r.is_local(b"src/._foo", false));
        assert!(r.is_local(b".env", false));
        assert!(!r.is_local(b"sub/.env", false));
        assert!(r.is_local(b"coverage", true));
        assert!(!r.is_local(b"coverage", false));
        assert!(r.is_local(b"a/b/debug.log", false));
        assert!(r.is_local(b"web/node_modules", true));
        assert!(!r.is_local(b"web/node_modules", false));
        assert!(!r.is_local(b"dist", true), "re-included");
        assert!(r.is_local(b"target", true));
        assert!(!r.is_local(b"src/main.rs", false));
        assert!(!r.is_local(FILE_NAME, false));
        assert!(r.is_local(RUNNER_DIR, true));
        assert!(!r.is_local(b"src/.dwfs", true));
    }

    #[test]
    fn anchored_patterns() {
        let c = WorkspaceConfig {
            format: 1,
            exclude: Exclude {
                add: vec!["/tmp/".into(), "data/*.bin".into()],
                include: vec!["target/".into()],
            },
            ..Default::default()
        };
        let r = Rules::new(&c).unwrap();
        assert!(r.is_local(b"tmp", true));
        assert!(!r.is_local(b"x/tmp", true));
        assert!(r.is_local(b"data/a.bin", false));
        assert!(!r.is_local(b"data/sub/a.bin", false));
        assert!(!r.is_local(b"target", true));
        assert!(WorkspaceConfig::parse("format = 2").is_err());
        assert!(WorkspaceConfig::parse("format = 1\nbogus = 1").is_err());
    }
}
