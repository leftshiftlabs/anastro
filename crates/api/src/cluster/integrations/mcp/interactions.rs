//! Server requests never run as instructions from a person. Every disclosure
//! waits for the acting-as person's response, including in full-access threads.
use super::*;
use anastro_api_types::mcp::{McpInteraction, McpInteractionReply, McpRequest};
use anastro_integrations::mcp::RequestHandler;

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_interactions))
        .routes(routes!(reply))
        .routes(routes!(request))
        .routes(routes!(catalog))
        .routes(routes!(status))
}
fn protocol_error(message: impl Into<String>) -> McpError {
    McpError::Invalid(message.into())
}

pub(super) fn handler(state: AppState, server: Server, thread: Uuid, user: Uuid) -> RequestHandler {
    Arc::new(move |method, params| {
        let (state, server) = (state.clone(), server.clone());
        Box::pin(async move {
            let db = crate::cluster::db(&state).map_err(|e| protocol_error(e.to_string()))?;
            let epoch = store::connection_epoch(db, server.id, user)
                .await
                .map_err(|e| protocol_error(e.to_string()))?;
            if method == "elicitation/create" {
                validate_schema(&params["requestedSchema"]).map_err(protocol_error)?;
                if params.get("url").is_some() || params.get("mode").is_some_and(|v| v != "form") {
                    return Err(protocol_error("only form elicitation is supported"));
                }
                let reply = ask(
                    &state,
                    &server,
                    thread,
                    user,
                    epoch,
                    &method,
                    params.clone(),
                )
                .await?;
                if reply["action"] == "accept" {
                    validate_content(&params["requestedSchema"], &reply["content"])
                        .map_err(protocol_error)?;
                }
                Ok(reply)
            } else if method == "sampling/createMessage" {
                // Context from this or other servers and the thread is never added implicitly.
                if params.get("includeContext").is_some_and(|v| v != "none") {
                    return Err(protocol_error(
                        "sampling cannot include conversation or other-server context",
                    ));
                }
                sampling_prompt(&params).map_err(protocol_error)?;
                let approved = ask(
                    &state,
                    &server,
                    thread,
                    user,
                    epoch,
                    &method,
                    params.clone(),
                )
                .await?;
                if approved["action"] != "accept" {
                    return Err(protocol_error("the person declined sampling"));
                }
                let params = approved
                    .get("content")
                    .filter(|v| v.is_object())
                    .cloned()
                    .unwrap_or(params);
                let prompt = sampling_prompt(&params).map_err(protocol_error)?;
                let db = crate::cluster::db(&state).map_err(|e| protocol_error(e.to_string()))?;
                let t = anastro_db::threads::get(db, thread)
                    .await
                    .map_err(|e| protocol_error(e.to_string()))?
                    .ok_or_else(|| protocol_error("thread gone"))?;
                // Membership is checked again after consent, before spending inference credit.
                let mut conn = db.read().await.map_err(|e| protocol_error(e.to_string()))?;
                let active: bool = sqlx::query_scalar(
                    "select exists(select from auth.users where id=$1 and disabled_at is null)",
                )
                .bind(user)
                .fetch_one(&mut *conn)
                .await
                .map_err(|e| protocol_error(e.to_string()))?;
                drop(conn);
                if !active || t.acting_as != user {
                    return Err(protocol_error("acting-as identity changed"));
                }
                let p = person(db, user)
                    .await
                    .map_err(|e| protocol_error(e.to_string()))?;
                require(
                    db,
                    &p,
                    Kind::Project,
                    &t.project_id.to_string(),
                    "project:editor",
                )
                .await
                .map_err(|e| protocol_error(e.to_string()))?;
                let inf = state
                    .inference
                    .as_ref()
                    .ok_or_else(|| protocol_error("inference is not configured"))?;
                let max_tokens = params["maxTokens"]
                    .as_u64()
                    .filter(|n| *n > 0 && *n <= 4096)
                    .ok_or_else(|| protocol_error("maxTokens must be between 1 and 4096"))?;
                let (model, text) = crate::cluster::inference::sample(
                    inf,
                    db,
                    crate::cluster::inference::OnBehalf {
                        org: server.org_id,
                        user,
                        project: Some(t.project_id),
                        thread: Some(thread),
                    },
                    params["systemPrompt"].as_str().unwrap_or(""),
                    &prompt,
                    max_tokens,
                )
                .await
                .map_err(|_| protocol_error("inference request failed"))?;
                let result = json!({"role":"assistant","content":{"type":"text","text":text},"model":model,"stopReason":"endTurn"});
                let approved = ask(
                    &state,
                    &server,
                    thread,
                    user,
                    epoch,
                    "sampling/review",
                    result.clone(),
                )
                .await?;
                if approved["action"] != "accept" {
                    return Err(protocol_error(
                        "the person declined sharing the generated response",
                    ));
                }
                let mut result = result;
                if let Some(text) = approved["content"].as_str() {
                    result["content"]["text"] = json!(text);
                }
                Ok(result)
            } else {
                Err(protocol_error("unsupported server request"))
            }
        })
    })
}
async fn person(db: &Db, user: Uuid) -> Result<Principal, ApiError> {
    let mut conn = db.read().await?;
    let row: Option<(String, Option<String>)> = sqlx::query_as(
        "select name,cluster_role from auth.users where id=$1 and disabled_at is null",
    )
    .bind(user)
    .fetch_optional(&mut *conn)
    .await?;
    let (name, cluster_role) =
        row.ok_or_else(|| ApiError::new(StatusCode::FORBIDDEN, "user disabled"))?;
    Ok(Principal::User {
        id: user,
        name,
        cluster_role,
        device: "mcp-interaction".into(),
        token: None,
    })
}
fn sampling_prompt(p: &Value) -> Result<String, String> {
    if p.get("includeContext").is_some_and(|v| v != "none") {
        return Err("sampling cannot include conversation context".into());
    }
    if p["maxTokens"].as_u64().is_some_and(|n| n == 0 || n > 4096) {
        return Err("maxTokens must be between 1 and 4096".into());
    }
    let messages = p["messages"]
        .as_array()
        .ok_or("sampling requires messages")?;
    if messages.is_empty() || messages.len() > 100 {
        return Err("sampling requires 1-100 messages".into());
    }
    let mut out = String::new();
    for m in messages {
        if !matches!(m["role"].as_str(), Some("user" | "assistant"))
            || m["content"]["type"] != "text"
        {
            return Err("sampling supports text user and assistant messages".into());
        }
        let text = m["content"]["text"]
            .as_str()
            .ok_or("invalid sampling text")?;
        out.push_str(m["role"].as_str().unwrap_or("user"));
        out.push_str(": ");
        out.push_str(text);
        out.push('\n');
    }
    if out.len() > 128 * 1024 {
        return Err("sampling prompt too large".into());
    }
    Ok(out)
}
async fn ask(
    state: &AppState,
    server: &Server,
    thread: Uuid,
    user: Uuid,
    epoch: i64,
    method: &str,
    params: Value,
) -> Result<Value, McpError> {
    let db = crate::cluster::db(state).map_err(|e| protocol_error(e.to_string()))?;
    validate_interaction(db, server, thread, user, epoch).await?;
    let id = Uuid::new_v4();
    let _cleanup = InteractionCleanup { db: db.clone(), id };
    let mut conn = db
        .write()
        .await
        .map_err(|e| protocol_error(e.to_string()))?;
    sqlx::query("delete from integrations.mcp_interactions where expires_at<now()")
        .execute(&mut *conn)
        .await
        .map_err(|e| protocol_error(e.to_string()))?;
    sqlx::query("insert into integrations.mcp_interactions(id,server_id,thread_id,user_id,method,params) values($1,$2,$3,$4,$5,$6)")
        .bind(id).bind(server.id).bind(thread).bind(user).bind(method).bind(params).execute(&mut *conn).await.map_err(|e|protocol_error(e.to_string()))?;
    drop(conn);
    let answer = tokio::time::timeout(Duration::from_secs(240), async {
        loop {
            let mut conn = db.read().await.map_err(|e| protocol_error(e.to_string()))?;
            let row: Option<Option<Value>> = sqlx::query_scalar(
                "select result from integrations.mcp_interactions where id=$1 and expires_at>now()",
            )
            .bind(id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(|e| protocol_error(e.to_string()))?;
            drop(conn);
            match row {
                Some(Some(v)) => return Ok(v),
                None => return Err(protocol_error("interaction expired or cancelled")),
                _ => {}
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        Err(protocol_error(
            "person did not respond before the request expired",
        ))
    });
    if let Ok(mut conn) = db.write().await {
        let _ = sqlx::query("delete from integrations.mcp_interactions where id=$1")
            .bind(id)
            .execute(&mut *conn)
            .await;
    }
    validate_interaction(db, server, thread, user, epoch).await?;
    answer
}

// Recheck after every human wait. Approval cannot preserve a removed server,
// project grant, acting-as identity or connection.
async fn validate_interaction(
    db: &Db,
    server: &Server,
    thread: Uuid,
    user: Uuid,
    epoch: i64,
) -> Result<(), McpError> {
    let current = store::server(db, server.id)
        .await
        .map_err(|e| protocol_error(e.to_string()))?
        .ok_or_else(|| protocol_error("server removed"))?;
    let t = anastro_db::threads::get(db, thread)
        .await
        .map_err(|e| protocol_error(e.to_string()))?
        .ok_or_else(|| protocol_error("thread removed"))?;
    if current.ciphertext != server.ciphertext
        || t.acting_as != user
        || (!current.projects.is_empty() && !current.projects.contains(&t.project_id))
        || store::connection_epoch(db, server.id, user)
            .await
            .map_err(|e| protocol_error(e.to_string()))?
            != epoch
    {
        return Err(protocol_error("server access changed during interaction"));
    }
    let p = person(db, user)
        .await
        .map_err(|e| protocol_error(e.to_string()))?;
    require(
        db,
        &p,
        Kind::Project,
        &t.project_id.to_string(),
        "project:editor",
    )
    .await
    .map_err(|e| protocol_error(e.to_string()))?;
    Ok(())
}

// MCP form elicitation is a flat object of primitive values. Reject anything
// the UI cannot faithfully display or validate instead of guessing its meaning.
fn validate_schema(schema: &Value) -> Result<(), String> {
    if schema["type"] != "object" {
        return Err("elicitation schema must be an object".into());
    }
    if schema.as_object().is_none_or(|o| {
        o.keys().any(|k| {
            ![
                "type",
                "properties",
                "required",
                "title",
                "description",
                "$schema",
                "additionalProperties",
            ]
            .contains(&k.as_str())
        })
    }) || schema
        .get("additionalProperties")
        .is_some_and(|v| v != false)
    {
        return Err("unsupported elicitation object constraint".into());
    }
    let props = schema["properties"]
        .as_object()
        .ok_or("elicitation requires properties")?;
    if props.len() > 30 {
        return Err("too many elicitation fields".into());
    }
    if let Some(required) = schema.get("required") {
        let fields = required.as_array().ok_or("required must be an array")?;
        if fields
            .iter()
            .any(|v| v.as_str().is_none_or(|k| !props.contains_key(k)))
        {
            return Err("required must name declared fields".into());
        }
    }
    for (name, p) in props {
        if p.as_object().is_none_or(|o| {
            o.keys().any(|k| {
                ![
                    "type",
                    "title",
                    "description",
                    "default",
                    "enum",
                    "enumNames",
                    "minLength",
                    "maxLength",
                    "minimum",
                    "maximum",
                ]
                .contains(&k.as_str())
            })
        }) {
            return Err("unsupported elicitation field constraint".into());
        }
        if let Some(choices) = p.get("enum") {
            // The UI sends string selections. Never coerce numeric or boolean enums.
            if p["type"] != "string"
                || choices
                    .as_array()
                    .is_none_or(|a| a.is_empty() || a.iter().any(|v| !v.is_string()))
            {
                return Err("elicitation choices must be strings".into());
            }
        }
        for key in ["minLength", "maxLength"] {
            if p.get(key)
                .is_some_and(|v| p["type"] != "string" || v.as_u64().is_none())
            {
                return Err("invalid string length constraint".into());
            }
        }
        for key in ["minimum", "maximum"] {
            if p.get(key).is_some_and(|v| {
                !matches!(p["type"].as_str(), Some("integer" | "number")) || !v.is_number()
            }) {
                return Err("invalid numeric constraint".into());
            }
        }
        if name.len() > 100
            || !matches!(
                p["type"].as_str(),
                Some("string" | "number" | "integer" | "boolean")
            )
        {
            return Err("elicitation fields must have primitive types".into());
        }
        if p["format"] == "password"
            || name.to_lowercase().contains("password")
            || name.to_lowercase().contains("secret")
            || name.to_lowercase().contains("token")
        {
            return Err("elicitation cannot request credentials".into());
        }
        if p.get("pattern").is_some() || p.get("$ref").is_some() || p.get("anyOf").is_some() {
            return Err("unsupported elicitation constraint".into());
        }
    }
    Ok(())
}
fn validate_content(schema: &Value, value: &Value) -> Result<(), String> {
    validate_schema(schema)?;
    let object = value
        .as_object()
        .ok_or("elicitation content must be an object")?;
    let properties = schema["properties"].as_object().ok_or("no properties")?;
    for required in schema["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if !object.contains_key(required) {
            return Err(format!("{required} is required"));
        }
    }
    for (key, v) in object {
        let p = properties.get(key).ok_or("unknown elicitation field")?;
        let valid = match p["type"].as_str() {
            Some("string") => v.is_string(),
            Some("boolean") => v.is_boolean(),
            Some("integer") => v.is_i64() || v.is_u64(),
            Some("number") => v.is_number(),
            _ => false,
        };
        if !valid {
            return Err(format!("invalid type for {key}"));
        }
        if let Some(choices) = p["enum"].as_array()
            && !choices.contains(v)
        {
            return Err(format!("invalid choice for {key}"));
        }
        if let Some(text) = v.as_str() {
            let n = text.chars().count() as u64;
            if p["minLength"].as_u64().is_some_and(|min| n < min)
                || p["maxLength"].as_u64().is_some_and(|max| n > max)
            {
                return Err(format!("invalid length for {key}"));
            }
        }
        if let Some(n) = v.as_f64()
            && (p["minimum"].as_f64().is_some_and(|min| n < min)
                || p["maximum"].as_f64().is_some_and(|max| n > max))
        {
            return Err(format!("out of range: {key}"));
        }
    }
    Ok(())
}
#[utoipa::path(get,path="/v1/threads/{id}/mcp/interactions",tag="mcp",operation_id="list_mcp_interactions",extensions(("x-roles"=json!(["project:viewer"])),("x-resource"=json!({"kind":"thread","path":"id"}))),params(("id"=Uuid,Path)),responses((status=200,body=Vec<McpInteraction>)))]
async fn list_interactions(
    State(state): State<AppState>,
    Extension(p): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<McpInteraction>>, ApiError> {
    let user = user_of(&p)?;
    let db = crate::cluster::db(&state)?;
    let mut conn = db.read().await?;
    let rows:Vec<(Uuid,String,String,Value)>=sqlx::query_as("select i.id,s.name,i.method,i.params from integrations.mcp_interactions i join integrations.mcp_servers s on s.id=i.server_id where i.thread_id=$1 and i.user_id=$2 and i.result is null and i.expires_at>now() order by i.id")
        .bind(id).bind(user).fetch_all(&mut *conn).await?;
    Ok(Json(
        rows.into_iter()
            .map(|(id, server, method, params)| McpInteraction {
                id,
                server,
                method,
                params,
            })
            .collect(),
    ))
}
#[utoipa::path(post,path="/v1/threads/{id}/mcp/interactions/{interaction}",tag="mcp",operation_id="reply_mcp_interaction",extensions(("x-roles"=json!(["project:editor"])),("x-resource"=json!({"kind":"thread","path":"id"}))),params(("id"=Uuid,Path),("interaction"=Uuid,Path)),request_body=McpInteractionReply,responses((status=204),(status=400,body=Problem)))]
async fn reply(
    State(state): State<AppState>,
    Extension(p): Extension<Principal>,
    Path((id, interaction)): Path<(Uuid, Uuid)>,
    Json(req): Json<McpInteractionReply>,
) -> Result<StatusCode, ApiError> {
    if p.api_token().is_some() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "a person must answer remote requests",
        ));
    }
    let user = user_of(&p)?;
    if !["accept", "decline", "cancel"].contains(&req.action.as_str()) {
        return Err(bad("invalid action"));
    }
    let db = crate::cluster::db(&state)?;
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let row:Option<(String,Value)>=sqlx::query_as("select method,params from integrations.mcp_interactions where id=$1 and thread_id=$2 and user_id=$3 and result is null and expires_at>now() for update")
        .bind(interaction).bind(id).bind(user).fetch_optional(&mut *tx).await?;
    let (method, params) =
        row.ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no pending interaction for you"))?;
    if method == "elicitation/create" && req.action == "accept" {
        validate_content(
            &params["requestedSchema"],
            req.content.as_ref().unwrap_or(&Value::Null),
        )
        .map_err(bad)?;
    }
    if method == "sampling/createMessage"
        && req.action == "accept"
        && let Some(content) = &req.content
    {
        sampling_prompt(content).map_err(bad)?;
    }
    if method == "sampling/review"
        && req
            .content
            .as_ref()
            .is_some_and(|v| !v.is_string() || v.as_str().is_some_and(|s| s.len() > 128 * 1024))
    {
        return Err(bad("review content must be text under 128 KiB"));
    }
    let result = if req.action == "accept" && req.content.is_some() {
        json!({"action":req.action,"content":req.content})
    } else {
        json!({"action":req.action})
    };
    sqlx::query("update integrations.mcp_interactions set result=$2 where id=$1")
        .bind(interaction)
        .bind(result)
        .execute(&mut *tx)
        .await?;
    anastro_db::emit_event(
        &mut *tx,
        "mcp.interaction_answered",
        &p.subject(),
        json!({"thread":id,"interaction":interaction,"action":req.action,"method":method}),
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

const METHODS: &[&str] = &[
    "resources/list",
    "resources/templates/list",
    "resources/read",
    "prompts/list",
    "prompts/get",
];
#[utoipa::path(post,path="/v1/threads/{id}/mcp/request",tag="mcp",operation_id="request_thread_mcp",extensions(("x-roles"=json!(["project:editor","thread"])),("x-resource"=json!({"kind":"thread","path":"id"}))),params(("id"=Uuid,Path)),request_body=McpRequest,responses((status=200,body=Value)))]
async fn request(
    State(state): State<AppState>,
    Extension(p): Extension<Principal>,
    Path(id): Path<Uuid>,
    Json(req): Json<McpRequest>,
) -> Result<Json<Value>, ApiError> {
    let (project, user) = own_thread(&p, id)?;
    if !METHODS.contains(&req.method.as_str()) {
        return Err(bad("unsupported MCP method"));
    }
    if !req.params.is_object() {
        return Err(bad("MCP params must be an object"));
    }
    let (i, db) = integrations(&state)?;
    let s = store::project_servers(db, project)
        .await?
        .into_iter()
        .find(|s| s.name == req.server)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no server in this project"))?;
    let result = i
        .run_with_handler(
            db,
            &s,
            Some(user),
            Op::Request(&req.method, &req.params),
            Some(handler(state.clone(), s.clone(), id, user)),
        )
        .await;
    store::record_call(
        db,
        &s,
        &req.method,
        id,
        user,
        if result.is_ok() { "ok" } else { "failed" },
    )
    .await?;
    let Out::Result(result) = result? else {
        unreachable!()
    };
    Ok(Json(result))
}
#[utoipa::path(post,path="/v1/mcp-servers/{id}/catalog",tag="mcp",operation_id="browse_mcp_catalog",extensions(("x-roles"=json!(["authenticated"]))),params(("id"=Uuid,Path)),request_body=McpRequest,responses((status=200,body=Value)))]
async fn catalog(
    State(state): State<AppState>,
    Extension(p): Extension<Principal>,
    Path(id): Path<Uuid>,
    Json(req): Json<McpRequest>,
) -> Result<Json<Value>, ApiError> {
    if !METHODS.contains(&req.method.as_str()) {
        return Err(bad("unsupported MCP method"));
    }
    let (i, db) = integrations(&state)?;
    let s = server_for(db, &p, id, "org:viewer").await?;
    let Out::Result(result) = i
        .run(db, &s, p.user(), Op::Request(&req.method, &req.params))
        .await?
    else {
        unreachable!()
    };
    Ok(Json(result))
}
#[utoipa::path(get,path="/v1/threads/{id}/mcp/status",tag="mcp",operation_id="thread_mcp_status",extensions(("x-roles"=json!(["project:viewer"])),("x-resource"=json!({"kind":"thread","path":"id"}))),params(("id"=Uuid,Path)),responses((status=200,body=Vec<McpServer>)))]
async fn status(
    State(state): State<AppState>,
    Extension(p): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<McpServer>>, ApiError> {
    let user = user_of(&p)?;
    let (_, db) = integrations(&state)?;
    let t = anastro_db::threads::get(db, id)
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "thread gone"))?;
    if t.acting_as != user {
        return Ok(Json(Vec::new()));
    }
    let servers = store::project_servers(db, t.project_id).await?;
    let mut out = Vec::new();
    for s in servers {
        let c = store::connection(db, s.id, user).await?;
        out.push(view(&s, c.as_ref()));
    }
    Ok(Json(out))
}
struct InteractionCleanup {
    db: Db,
    id: Uuid,
}
impl Drop for InteractionCleanup {
    fn drop(&mut self) {
        let (db, id) = (self.db.clone(), self.id);
        tokio::spawn(async move {
            if let Ok(mut conn) = db.write().await {
                let _ = sqlx::query("delete from integrations.mcp_interactions where id=$1")
                    .bind(id)
                    .execute(&mut *conn)
                    .await;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_primitive_elicitation_and_refuses_credentials() {
        let schema = json!({"type":"object","properties":{"age":{"type":"integer","minimum":18},"name":{"type":"string","enum":["a","b"]}},"required":["age"]});
        assert!(validate_content(&schema, &json!({"age":20,"name":"a"})).is_ok());
        for bad in [
            json!({}),
            json!({"age":17}),
            json!({"age":20.5}),
            json!({"age":20,"name":"c"}),
            json!({"age":20,"other":true}),
        ] {
            assert!(validate_content(&schema, &bad).is_err());
        }
        assert!(
            validate_schema(&json!({"type":"object","properties":{"api_token":{"type":"string"}}}))
                .is_err()
        );
    }
    #[test]
    fn refuses_elicitation_constraints_the_ui_cannot_enforce() {
        for extra in [
            json!({"format":"email"}),
            json!({"oneOf":[{"const":"a"}]}),
            json!({"allOf":[]}),
            json!({"exclusiveMinimum":0}),
            json!({"enum":[1,2]}),
            json!({"minLength":-1}),
        ] {
            let mut property = json!({"type":"string"});
            property
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            assert!(
                validate_schema(&json!({"type":"object","properties":{"answer":property}}))
                    .is_err(),
                "{extra}"
            );
        }
        for required in [json!("answer"), json!(["missing"]), json!([true])] {
            assert!(validate_schema(&json!({"type":"object","properties":{"answer":{"type":"string"}},"required":required})).is_err());
        }
        assert!(validate_schema(&json!({"type":"object","properties":{},"oneOf":[]})).is_err());
    }
    #[test]
    fn sampling_uses_only_supplied_text() {
        assert_eq!(
            sampling_prompt(
                &json!({"messages":[{"role":"user","content":{"type":"text","text":"hi"}}]})
            )
            .unwrap(),
            "user: hi\n"
        );
        assert!(
            sampling_prompt(
                &json!({"messages":[{"role":"system","content":{"type":"text","text":"hi"}}]})
            )
            .is_err()
        );
    }
}
