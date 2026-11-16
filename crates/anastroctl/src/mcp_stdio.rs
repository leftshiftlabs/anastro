//! Anastro's MCP server on stdio (§18.2), shared by `anastroctl mcp serve` and
//! the desktop app's `anastro mcp serve`. It reads newline-delimited JSON-RPC
//! on stdin and posts each message to `/mcp` over iroh, as this device, so the
//! cluster has no HTTPS endpoint or OAuth for it. Stdout carries only JSON-RPC.

use anastro_api_types::WhoAmI;
use anastro_iroh_transport::Method;
use anyhow::{Context as _, bail};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use crate::remote::Session;

/// Serve MCP on stdin and stdout until stdin closes. Fails first, before any
/// JSON-RPC, if the cluster doesn't know this device as a user.
pub async fn serve(session: &Session) -> anyhow::Result<()> {
    let me: WhoAmI = session
        .call(None, Method::GET, "/v1/auth/whoami", None)
        .await
        .context("reaching the cluster as this device")?;
    if !matches!(me, WhoAmI::User { .. }) {
        bail!(
            "this device isn't signed in to the cluster: sign in with `anastroctl login` or the Anastro app"
        );
    }
    let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
    let writer = tokio::spawn(async move {
        let mut out = tokio::io::stdout();
        while let Some(message) = rx.recv().await {
            let mut line = message.to_string();
            line.push('\n');
            out.write_all(line.as_bytes()).await?;
            out.flush().await?;
        }
        anyhow::Ok(())
    });
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut calls = tokio::task::JoinSet::new();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let message: Value = match serde_json::from_str(&line) {
            Ok(m) => m,
            Err(e) => {
                let _ = tx.send(error(Value::Null, -32700, &format!("parse error: {e}")));
                continue;
            }
        };
        // Requests run side by side, so a long tool call doesn't hold up a ping.
        let (session, tx) = (session.clone(), tx.clone());
        calls.spawn(async move {
            let id = message.get("id").cloned();
            match session
                .call::<Value>(None, Method::POST, "/mcp", Some(&message))
                .await
            {
                // A notification, accepted with nothing to say.
                Ok(Value::Null) => {}
                Ok(reply) => {
                    let _ = tx.send(reply);
                }
                Err(e) => {
                    if let Some(id) = id {
                        let _ = tx.send(error(id, -32603, &format!("{e:#}")));
                    }
                }
            }
        });
    }
    while calls.join_next().await.is_some() {}
    drop(tx);
    writer.await?
}

fn error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}
