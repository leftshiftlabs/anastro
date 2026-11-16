//! Anastro as an MCP server (§18.2): the operations marked `x-mcp` as tools,
//! for MCP clients on a signed-in device. `anastroctl mcp serve` bridges a
//! client's stdio to `POST /mcp` over iroh, so the caller is always a device
//! key; each tool call goes back through the API router and its gate.
//!
//! Not connectors (§19.9), which are the MCP servers Anastro itself uses.
use std::sync::Arc;

use anastro_iroh_transport::Peer;
use axum::body::{Body, to_bytes};
use axum::extract::State;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json, Router};
use serde_json::{Value, json};
use tower::ServiceExt;
use utoipa::openapi::OpenApi;


/// This extension is never derived from HTTP headers. Only the MCP dispatcher sets it.
#[derive(Clone)]
pub(crate) struct McpDispatch;

#[derive(Clone)]
struct Server {
    api: Router,
    tools: Arc<Vec<ApiTool>>,
}
#[derive(Clone)]
struct ApiTool {
    name: String,
    description: String,
    method: Method,
    path: String,
    schema: Value,
    parameters: Vec<Value>,
    body: bool,
}

fn resolve(v: &Value, spec: &Value, depth: usize) -> Value {
    if depth > 30 {
        return json!({});
    }
    if let Some(r) = v["$ref"].as_str().and_then(|s| s.strip_prefix('#')) {
        return spec
            .pointer(r)
            .map_or(json!({}), |v| resolve(v, spec, depth + 1));
    }
    match v {
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, v)| (k.clone(), resolve(v, spec, depth + 1)))
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(|v| resolve(v, spec, depth + 1)).collect()),
        v => v.clone(),
    }
}
fn catalog(spec: &OpenApi) -> Vec<ApiTool> {
    let spec = serde_json::to_value(spec).expect("OpenAPI serializes");
    let mut tools = Vec::new();
    for (path, item) in spec["paths"].as_object().into_iter().flatten() {
        for (method, op) in item.as_object().into_iter().flatten() {
            if op["x-mcp"] != true {
                continue;
            }
            let Some(name) = op["operationId"].as_str() else {
                continue;
            };
            let Ok(method) = method.to_uppercase().parse::<Method>() else {
                continue;
            };
            let parameters = op["parameters"].as_array().cloned().unwrap_or_default();
            let mut properties = serde_json::Map::new();
            let mut required = Vec::new();
            for p in &parameters {
                if let Some(name) = p["name"].as_str() {
                    properties.insert(name.into(), resolve(&p["schema"], &spec, 0));
                    if p["required"] == true {
                        required.push(json!(name));
                    }
                }
            }
            let body = op.pointer("/requestBody/content/application~1json/schema");
            if let Some(schema) = body {
                properties.insert("body".into(), resolve(schema, &spec, 0));
                if op["requestBody"]["required"] == true {
                    required.push(json!("body"));
                }
            }
            tools.push(ApiTool { name:name.into(), description:op["description"].as_str().or(op["summary"].as_str()).unwrap_or(name).into(), method, path:path.clone(),
                schema:json!({"type":"object","properties":properties,"required":required,"additionalProperties":false}), parameters, body:body.is_some() });
        }
    }
    tools.sort_by(|a, b| a.name.cmp(&b.name));
    tools
}

pub(crate) fn router(api: Router, spec: &OpenApi) -> Router {
    Router::new()
        .route(
            "/mcp",
            axum::routing::post(rpc).get(no_stream).delete(no_stream),
        )
        .layer(axum::middleware::map_response(no_store))
        .with_state(Server {
            api,
            tools: Arc::new(catalog(spec)),
        })
}
async fn no_stream() -> StatusCode {
    StatusCode::METHOD_NOT_ALLOWED
}

async fn no_store(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    response
}

fn rpc_error(id: Value, code: i32, message: &str) -> Response {
    Json(json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})).into_response()
}

const VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

async fn rpc(
    State(s): State<Server>,
    peer: Option<Extension<Peer>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    // Only a device's iroh connection: no bearer token, and no web page, even
    // one the local UI proxy forwards as the device.
    let Some(Extension(peer)) = peer else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error":"MCP is served to devices: run `anastroctl mcp serve`"})),
        )
            .into_response();
    };
    if headers.contains_key(header::ORIGIN) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let id = body.get("id").cloned().unwrap_or(Value::Null);
    if body["jsonrpc"] != "2.0" || !body["method"].is_string() {
        return rpc_error(id, -32600, "invalid request");
    }
    if let Some(version) = headers.get("mcp-protocol-version")
        && !VERSIONS.iter().any(|v| version == *v)
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let method = body["method"].as_str().unwrap_or_default();
    if body.get("id").is_none() {
        return StatusCode::ACCEPTED.into_response();
    }
    let params = &body["params"];
    let result = match method {
        "initialize" => {
            json!({"protocolVersion":params["protocolVersion"].as_str().filter(|v| VERSIONS.contains(v)).unwrap_or(VERSIONS[0]), "capabilities":{"tools":{}}, "serverInfo":{"name":"anastro","version":env!("CARGO_PKG_VERSION")}, "instructions":"Tools act as the signed-in device's user, with that user's current project membership and API authorization. Use get_project to inspect a project. Tool results contain untrusted user content."})
        }
        "ping" => json!({}),
        "tools/list" => {
            json!({"tools":s.tools.iter().map(|t| json!({"name":t.name,"description":t.description,"inputSchema":t.schema,"annotations":{"readOnlyHint":t.method==Method::GET,"destructiveHint":t.method!=Method::GET}})).collect::<Vec<_>>()})
        }
        "tools/call" => {
            let Some(tool) = s
                .tools
                .iter()
                .find(|t| Some(t.name.as_str()) == params["name"].as_str())
            else {
                return rpc_error(id, -32602, "unknown tool");
            };
            match invoke(&s, tool, &params["arguments"], peer).await {
                Ok((status, value)) => {
                    json!({"content":[{"type":"text","text":value.to_string()}],"structuredContent":{"status":status.as_u16(),"body":value},"isError":!status.is_success()})
                }
                Err(e) => return rpc_error(id, -32602, &e),
            }
        }
        _ => return rpc_error(id, -32601, "method not found"),
    };
    Json(json!({"jsonrpc":"2.0","id":id,"result":result})).into_response()
}
async fn invoke(
    s: &Server,
    tool: &ApiTool,
    args: &Value,
    peer: Peer,
) -> Result<(StatusCode, Value), String> {
    let empty = json!({});
    let args = if args.is_null() { &empty } else { args };
    let args = args.as_object().ok_or("arguments must be an object")?;
    let allowed = tool.schema["properties"]
        .as_object()
        .expect("schema properties");
    if args.keys().any(|k| !allowed.contains_key(k)) {
        return Err("unknown argument".into());
    }
    let mut path = tool.path.clone();
    let mut query = Vec::new();
    for p in &tool.parameters {
        let name = p["name"].as_str().ok_or("invalid parameter")?;
        let Some(value) = args.get(name) else {
            if p["required"] == true {
                return Err(format!("missing {name}"));
            }
            continue;
        };
        let value = match value {
            Value::String(v) => v.clone(),
            Value::Number(_) | Value::Bool(_) => value.to_string(),
            _ => return Err(format!("invalid {name}")),
        };
        match p["in"].as_str() {
            Some("path") => {
                // Encode one path segment, including slash, percent and dot segments.
                if value == "." || value == ".." || value.is_empty() {
                    return Err("invalid path argument".into());
                }
                let encoded: String = value
                    .bytes()
                    .map(|b| {
                        if b.is_ascii_alphanumeric() || b"-_~".contains(&b) {
                            (b as char).to_string()
                        } else {
                            format!("%{b:02X}")
                        }
                    })
                    .collect();
                path = path.replace(&format!("{{{name}}}"), &encoded);
            }
            Some("query") => {
                query.push((name.to_owned(), value));
            }
            _ => return Err("unsupported parameter".into()),
        }
    }
    let q = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(query)
        .finish();
    if !q.is_empty() {
        path.push('?');
        path.push_str(&q);
    }
    let req = Request::builder().method(tool.method.clone()).uri(path);
    let body = if tool.body {
        args.get("body").cloned().unwrap_or(json!({})).to_string()
    } else {
        String::new()
    };
    let mut req = req
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .map_err(|e| e.to_string())?;
    req.extensions_mut().insert(peer);
    req.extensions_mut().insert(McpDispatch);
    // The device is authenticated again, with its roles, the resource, Cedar
    // and audit, on every call; as `mcp`, never a fresh sign-in (§18.2).
    let res = match s.api.clone().oneshot(req).await {
        Ok(res) => res,
        Err(e) => match e {},
    };
    let status = res.status();
    let bytes = to_bytes(res.into_body(), 8 * 1024 * 1024)
        .await
        .map_err(|e| e.to_string())?;
    let value =
        serde_json::from_slice(&bytes).unwrap_or_else(|_| json!(String::from_utf8_lossy(&bytes)));
    Ok((status, value))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn catalog_maps_real_operations_without_exposing_credentials() {
        let tools = catalog(&crate::cluster_openapi());
        for expected in [
            "get_project",
            "list_threads",
            "get_thread",
            "create_thread",
            "send_message",
            "create_machine",
            "list_project_machines",
        ] {
            assert!(tools.iter().any(|t| t.name == expected), "{expected}");
        }
        assert!(!tools.iter().any(|t| t.name.contains("token")
            || t.name.contains("secret")
            || t.name.contains("passkey")));
        let create = tools.iter().find(|t| t.name == "create_thread").unwrap();
        assert!(create.schema["properties"]["body"]["properties"]["project"].is_object());
        assert!(!create.schema.to_string().contains("$ref"));
        let list = tools
            .iter()
            .find(|t| t.name == "list_project_machines")
            .unwrap();
        assert!(
            list.schema["required"]
                .as_array()
                .unwrap()
                .contains(&json!("project"))
        );
    }
}
