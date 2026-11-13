//! A VM's DWFS runner may use only that machine's workspace, even when
//! other machines share the physical host's registered runner identity.
use crate::vm::Manager;
use anastro_agent_proto::WorkspaceSpec;
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
};
use http_body_util::Full;
use hyper_util::rt::TokioIo;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};
use uuid::Uuid;

#[derive(Default)]
struct Scope {
    leases: HashMap<String, String>,
    snapshots: HashSet<String>,
    lineage: Option<String>,
    providers: HashSet<String>,
}

impl Scope {
    fn allows(&self, ws: &WorkspaceSpec, method: &Method, path: &str, body: &Value) -> bool {
        let parts: Vec<_> = path.split('/').collect();
        let lease = |id: Option<&str>| id.is_some_and(|id| self.leases.contains_key(id));
        match parts.as_slice() {
            ["", "dwfs", "1", "v1", "leases"] if method == Method::POST => {
                (body["mode"] == "rw"
                    && body["branch"] == ws.branch.to_string()
                    && body["snapshot"].is_null())
                    || (body["mode"] == "ro"
                        && body["branch"].is_null()
                        && body["snapshot"]
                            .as_str()
                            .is_some_and(|s| self.snapshots.contains(s)))
            }
            // A renewed lease's response is checked before returning it. This
            // permits adoption after the physical host agent restarts.
            ["", "dwfs", "1", "v1", "leases", id, "renew"] => {
                method == Method::POST && lease(Some(id))
            }
            ["", "dwfs", "1", "v1", "leases", id, "presign"] => {
                method == Method::POST && lease(Some(id))
            }
            ["", "dwfs", "1", "v1", "leases", id, "handoff-target"] => {
                method == Method::GET && lease(Some(id))
            }
            ["", "dwfs", "1", "v1", "peers"] => {
                method == Method::POST && lease(body["lease"].as_str())
            }
            // The root-owned peer server in this VM verifies an incoming
            // peer's lease online before serving ciphertext from this org.
            ["", "dwfs", "1", "v1", "leases", "authorize-peer"] => {
                method == Method::POST && body["org"] == ws.org.to_string()
            }
            // The control plane validates the source token and scheduled
            // destination. Do not return its lease until accept scopes it.
            ["", "dwfs", "1", "v1", "leases", "transfer"] => method == Method::POST,
            ["", "dwfs", "1", "v1", "leases", id] => method == Method::DELETE && lease(Some(id)),
            ["", "dwfs-peer", "1", provider, "v1", action] => {
                method == Method::POST
                    && self.providers.contains(*provider)
                    && body["token"]
                        .as_str()
                        .is_some_and(|t| !t.is_empty() && self.leases.values().any(|own| own == t))
                    && match *action {
                        "object" => body["org"] == ws.org.to_string(),
                        "handoff" => body["snapshot"]
                            .as_str()
                            .is_some_and(|s| self.snapshots.contains(s)),
                        _ => false,
                    }
            }
            ["", "dwfs", "1", "v1", "branches", branch, "commit"] => {
                method == Method::POST
                    && *branch == ws.branch.to_string()
                    && lease(body["lease"].as_str())
            }
            ["", "dwfs", "1", "v1", "locations"]
            | ["", "dwfs", "1", "v1", "locations", "lookup"] => {
                method == Method::POST && lease(body["lease"].as_str())
            }
            ["", "dwfs", "1", "v1", "snapshots", snapshot] => {
                method == Method::GET && self.snapshots.contains(*snapshot)
            }
            ["", "dwfs", "1", "v1", "snapshots", snapshot, "portable"] => {
                method == Method::POST
                    && self.snapshots.contains(*snapshot)
                    && lease(body["lease"].as_str())
            }
            ["", "dwfs", "1", "v1", "snapshots", snapshot, "providers"] => {
                method == Method::POST
                    && self.snapshots.contains(*snapshot)
                    && lease(body["lease"].as_str())
            }
            ["", "dwfs-key", "1", "v1", "unwrap"] => {
                method == Method::POST
                    && body["token"].as_str().is_some_and(|token| {
                        !token.is_empty() && self.leases.values().any(|t| t == token)
                    })
            }
            _ => false,
        }
    }

    fn accept(
        &mut self,
        ws: &WorkspaceSpec,
        path: &str,
        request: &Value,
        response: &Value,
    ) -> bool {
        if path == "/dwfs/1/v1/leases"
            || path.ends_with("/renew")
            || path == "/dwfs/1/v1/leases/transfer"
        {
            let rw = response["mode"] == "rw";
            let same_lineage = response["lineage"]
                .as_str()
                .is_some_and(|l| self.lineage.as_deref() == Some(l));
            if response["org"] != ws.org.to_string()
                || !(if rw {
                    response["workspace"] == ws.workspace.to_string()
                        && response["branch"] == ws.branch.to_string()
                } else if path.ends_with("/transfer") {
                    response["workspace"] == ws.workspace.to_string()
                } else {
                    same_lineage
                })
            {
                return false;
            }
            if rw || path.ends_with("/transfer") {
                self.lineage = response["lineage"].as_str().map(str::to_owned);
            }
            let (Some(id), Some(token)) = (response["id"].as_str(), response["token"].as_str())
            else {
                return false;
            };
            self.leases.insert(id.into(), token.into());
            if let Some(head) = response["snapshot"].as_str() {
                self.snapshots.insert(head.into());
            }
        } else if path.starts_with("/dwfs/1/v1/snapshots/")
            && !path.ends_with("/portable")
            && !path.ends_with("/providers")
        {
            if response["org"] != ws.org.to_string()
                || !(response["workspace"] == ws.workspace.to_string()
                    || response["lineage"]
                        .as_str()
                        .is_some_and(|l| self.lineage.as_deref() == Some(l)))
            {
                return false;
            }
            if let Some(id) = response["id"].as_str() {
                self.snapshots.insert(id.into());
            }
            // A fork's head may belong to its source workspace. Only the
            // known head and its ancestors are readable across workspaces.
            if let Some(parent) = response["parent"].as_str() {
                self.snapshots.insert(parent.into());
            }
        } else if path.ends_with("/commit")
            && let Some(snapshot) = request["snapshot"].as_str()
        {
            self.snapshots.insert(snapshot.into());
        } else if path == "/dwfs/1/v1/peers" {
            if let Some(routes) = response.as_array() {
                self.providers.extend(
                    routes
                        .iter()
                        .filter_map(|r| r["ticket"].as_str().map(str::to_owned)),
                );
            }
        } else if path.ends_with("/handoff-target")
            && let Some(target) = response.as_str()
        {
            self.providers.insert(target.into());
        }
        true
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SavedScope {
    workspace: WorkspaceSpec,
    lease_ids: Vec<String>,
    snapshots: HashSet<String>,
    lineage: Option<String>,
    #[serde(default)]
    providers: HashSet<String>,
}

struct Proxy {
    manager: Arc<Manager>,
    machine: Uuid,
    scope: tokio::sync::Mutex<Scope>,
}

pub async fn serve(listener: tokio::net::UnixListener, manager: Arc<Manager>, machine: Uuid) {
    let ws = manager.get(machine).and_then(|m| m.boot_workspace());
    let mut scope = Scope::default();
    if let Some(m) = manager.get(machine)
        && let Ok(bytes) = std::fs::read(m.dir().join("dwfs-scope.json"))
        && let Ok(saved) = serde_json::from_slice::<SavedScope>(&bytes)
        && Some(&saved.workspace) == ws.as_ref()
    {
        scope.leases = saved
            .lease_ids
            .into_iter()
            .map(|id| (id, String::new()))
            .collect();
        scope.snapshots = saved.snapshots;
        scope.lineage = saved.lineage;
        scope.providers = saved.providers;
    }
    let proxy = Arc::new(Proxy {
        manager,
        machine,
        scope: tokio::sync::Mutex::new(scope),
    });
    let _ = axum::serve(listener, Router::new().fallback(forward).with_state(proxy)).await;
}

async fn forward(State(proxy): State<Arc<Proxy>>, req: Request) -> Response {
    let Some(ws) = proxy
        .manager
        .get(proxy.machine)
        .and_then(|m| m.boot_workspace())
    else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Some(tart) = &proxy.manager.settings().tart else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let method = req.method().clone();
    let path = req.uri().path().to_owned();
    if req.uri().query().is_some() {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(body) = to_bytes(req.into_body(), 64 << 20).await else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let json = serde_json::from_slice(&body).unwrap_or(Value::Null);
    if !proxy.scope.lock().await.allows(&ws, &method, &path, &json) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let result = async {
        let stream = tokio::net::UnixStream::connect(&tart.upstream).await?;
        let (mut client, conn) =
            hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
        tokio::spawn(conn);
        let request = hyper::Request::builder()
            .method(method)
            .uri(&path)
            .header("host", "anastro")
            .header("content-type", "application/json")
            .body(Full::new(body))?;
        let response = client.send_request(request).await?;
        let (parts, body) = response.into_parts();
        let body = to_bytes(Body::new(body), 64 << 20).await?;
        if parts.status.is_success() {
            let mut scope = proxy.scope.lock().await;
            if !scope.accept(
                &ws,
                &path,
                &json,
                &serde_json::from_slice(&body).unwrap_or(Value::Null),
            ) {
                return Ok::<_, anyhow::Error>(StatusCode::FORBIDDEN.into_response());
            }
            if let Some(m) = proxy.manager.get(proxy.machine) {
                let saved = SavedScope {
                    workspace: ws.clone(),
                    lease_ids: scope.leases.keys().cloned().collect(),
                    snapshots: scope.snapshots.clone(),
                    lineage: scope.lineage.clone(),
                    providers: scope.providers.clone(),
                };
                // Persist IDs only. Lease tokens and unwrapped keys stay in memory.
                anastro_iroh_transport::write_atomic(
                    &m.dir().join("dwfs-scope.json"),
                    &serde_json::to_vec(&saved)?,
                    0o600,
                )?;
            }
        }
        let mut response = Response::new(Body::from(body));
        *response.status_mut() = parts.status;
        if let Some(content_type) = parts.headers.get("content-type") {
            response
                .headers_mut()
                .insert("content-type", content_type.clone());
        }
        Ok(response)
    };
    match tokio::time::timeout(std::time::Duration::from_secs(65), result).await {
        Ok(Ok(response)) => response,
        _ => StatusCode::BAD_GATEWAY.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn transfer_readers_and_provider_reports_stay_in_this_vms_workspace() {
        let ws = WorkspaceSpec {
            org: Uuid::new_v4(),
            workspace: Uuid::new_v4(),
            branch: Uuid::new_v4(),
        };
        let mut scope = Scope::default();
        let path = "/dwfs/1/v1/leases/transfer";
        assert!(scope.allows(&ws, &Method::POST, path, &Value::Null));
        let mut reader = json!({"id":"reader", "token":"reader-token", "org":ws.org, "workspace":Uuid::new_v4(), "mode":"ro", "lineage":"lineage", "snapshot":"head"});
        assert!(!scope.accept(&ws, path, &Value::Null, &reader));
        assert!(scope.leases.is_empty());
        reader["workspace"] = json!(ws.workspace);
        assert!(scope.accept(&ws, path, &Value::Null, &reader));
        assert!(scope.allows(
            &ws,
            &Method::POST,
            "/dwfs/1/v1/snapshots/head/providers",
            &json!({"lease":"reader"})
        ));
        assert!(!scope.allows(
            &ws,
            &Method::POST,
            "/dwfs/1/v1/snapshots/other/providers",
            &json!({"lease":"reader"})
        ));
        assert!(!scope.allows(
            &ws,
            &Method::POST,
            "/dwfs/1/v1/snapshots/head/providers",
            &json!({"lease":"another-vm"})
        ));
        assert!(scope.accept(
            &ws,
            "/dwfs/1/v1/snapshots/head/providers",
            &json!({"lease":"reader"}),
            &Value::Null
        ));
        assert!(scope.accept(&ws, "/dwfs/1/v1/leases/reader/renew", &Value::Null, &reader));
    }
    #[test]
    fn vm_cannot_use_another_machines_grants_leases_or_keys() {
        let ws = WorkspaceSpec {
            org: Uuid::new_v4(),
            workspace: Uuid::new_v4(),
            branch: Uuid::new_v4(),
        };
        let mut scope = Scope::default();
        let path = "/dwfs/1/v1/leases";
        assert!(!scope.allows(
            &ws,
            &Method::POST,
            path,
            &json!({"mode":"rw","branch":Uuid::new_v4()})
        ));
        assert!(scope.allows(
            &ws,
            &Method::POST,
            path,
            &json!({"mode":"rw","branch":ws.branch})
        ));
        let lease = json!({"id":"lease","token":"secret-token","org":ws.org,"workspace":ws.workspace,"branch":ws.branch,"lineage":"lineage","mode":"rw"});
        assert!(scope.accept(&ws, path, &Value::Null, &lease));
        assert!(scope.allows(
            &ws,
            &Method::POST,
            "/dwfs-key/1/v1/unwrap",
            &json!({"token":"secret-token"})
        ));
        assert!(!scope.allows(
            &ws,
            &Method::POST,
            "/dwfs-key/1/v1/unwrap",
            &json!({"token":"other-token"})
        ));
        assert!(!scope.allows(
            &ws,
            &Method::DELETE,
            "/dwfs/1/v1/leases/other",
            &Value::Null
        ));
        assert!(!scope.allows(
            &ws,
            &Method::GET,
            "/dwfs/1/v1/snapshots/sibling",
            &Value::Null
        ));
        scope.snapshots.insert("head".into());
        assert!(scope.allows(&ws, &Method::GET, "/dwfs/1/v1/snapshots/head", &Value::Null));
        assert!(scope.accept(&ws, "/dwfs/1/v1/snapshots/head", &Value::Null,
            &json!({"id":"head", "parent":"ancestor", "org":ws.org, "workspace":ws.workspace, "lineage":"lineage"})));
        assert!(scope.allows(
            &ws,
            &Method::GET,
            "/dwfs/1/v1/snapshots/ancestor",
            &Value::Null
        ));
        assert!(!scope.accept(
            &ws,
            "/dwfs/1/v1/leases/other/renew",
            &Value::Null,
            &json!({"mode":"rw","org":ws.org,"workspace":Uuid::new_v4(),"branch":Uuid::new_v4()})
        ));
        assert!(!scope.accept(
            &ws,
            "/dwfs/1/v1/snapshots/other",
            &Value::Null,
            &json!({"org":ws.org,"workspace":Uuid::new_v4(),"lineage":"other"})
        ));
        assert!(!scope.allows(
            &ws,
            &Method::POST,
            "/dwfs/1/v1/workspaces/other/retain-sets/test",
            &Value::Null
        ));
        let object = json!({"token":"secret-token", "org":ws.org, "kind":"pack", "id":"pack"});
        let peer = "/dwfs-peer/1/authorized-ticket/v1/object";
        assert!(!scope.allows(&ws, &Method::POST, peer, &object));
        assert!(scope.accept(
            &ws,
            "/dwfs/1/v1/peers",
            &Value::Null,
            &json!([{"ticket":"authorized-ticket"}])
        ));
        assert!(scope.allows(&ws, &Method::POST, peer, &object));
        assert!(!scope.allows(
            &ws,
            &Method::POST,
            peer,
            &json!({"token":"other-token", "org":ws.org})
        ));
        assert!(!scope.allows(
            &ws,
            &Method::POST,
            peer,
            &json!({"token":"secret-token", "org":Uuid::new_v4()})
        ));
        assert!(scope.allows(
            &ws,
            &Method::POST,
            "/dwfs/1/v1/leases/authorize-peer",
            &json!({"org":ws.org})
        ));
    }
}
