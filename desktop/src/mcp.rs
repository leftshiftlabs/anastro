//! `anastro mcp serve`: Anastro's MCP server on stdio (§18.2), for an MCP
//! client that launches the app's binary instead of `anastroctl`. It starts no
//! window, tray or single-instance lock, keeps stdout for JSON-RPC, and
//! connects as the device the app signs in as, to the cluster it last showed.

use std::path::PathBuf;
use std::process::ExitCode;

use anastroctl_lib::{mcp_stdio, remote};

/// `identifier` in tauri.conf.json: where Tauri keeps the app's config.
const IDENTIFIER: &str = "com.leftshift.anastro";

/// `<binary> mcp serve`, and nothing else.
pub fn wanted(args: &[String]) -> bool {
    matches!(args, [_, a, b] if a == "mcp" && b == "serve")
}

pub fn serve() -> ExitCode {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => return fail(&e.into()),
    };
    match runtime.block_on(run()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail(&e),
    }
}

fn fail(e: &anyhow::Error) -> ExitCode {
    eprintln!("anastro mcp serve: {e:#}");
    ExitCode::FAILURE
}

async fn run() -> anyhow::Result<()> {
    let client_file = std::env::var_os("ANASTROCONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(remote::default_path);
    let context = std::env::var("ANASTRO_CONTEXT").ok().or_else(|| {
        let saved = config_dir()?.join(IDENTIFIER).join("context");
        crate::load_saved_context(&client_file, &saved)
    });
    let session =
        remote::Session::open(&client_file, context.as_deref(), crate::identity()?).await?;
    let result = mcp_stdio::serve(&session).await;
    session.close().await;
    result
}

/// The platform's per-user config directory, as Tauri's `app_config_dir`
/// resolves it.
fn config_dir() -> Option<PathBuf> {
    let home = || std::env::home_dir();
    if cfg!(target_os = "macos") {
        return Some(home()?.join("Library/Application Support"));
    }
    if cfg!(windows) {
        return std::env::var_os("APPDATA").map(PathBuf::from);
    }
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| Some(home()?.join(".config")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_mcp_serve_runs_the_server() {
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(wanted(&args(&["anastro", "mcp", "serve"])));
        for other in [
            &["anastro"][..],
            &["anastro", "mcp"],
            &["anastro", "mcp", "serve", "extra"],
            &["anastro", "anastro://threads/1"],
        ] {
            assert!(!wanted(&args(other)), "{other:?}");
        }
    }

    #[test]
    fn identifier_matches_the_app_config() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(conf["identifier"], IDENTIFIER);
    }
}
