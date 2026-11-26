//! Secrets from 1Password (§19.4–§19.7): connections, the binding picker,
//! bindings and their approvals, what machines are given, and agents' saves.
//! Every 1Password call goes through `opd`.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use anastro_agent_proto::secrets::{
    DeclaredSecret, MachineSecrets, SaveSecret, SecretSaved, SecretTarget, SecretValue,
    SecretsRequest, Withheld, WithheldReason,
};
use anastro_api_types::Problem;
use anastro_api_types::integrations::{
    Approval, ApprovalStatus, BindSecret, ConnectOnePassword, ConnectionStatus, Decide, DecideSave,
    OpConnection, OpField, OpItem, OpItemFields, OpVault, ProjectSecrets, SaveApproval, SaveStatus,
    SecretApproval, SecretBinding, SecretNeed, SecretSave, SecretSettings, UpdateConnection,
};
use anastro_db::Db;
use anastro_db::integrations::{self as store, Connection, MachineContext};
use anastro_integrations::opd::{
    self, Connect, GetItem, ItemKind, ListItems, OpError, Reference, Resolve, Token,
};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::{Integrations, integrations, now, op_error};
use crate::auth::{Access, Principal, Resource};
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_op_connections, connect_onepassword))
        .routes(routes!(update_op_connection, disconnect_onepassword))
        .routes(routes!(list_op_items))
        .routes(routes!(get_op_item))
        .routes(routes!(list_project_secrets))
        .routes(routes!(bind_secret, unbind_secret))
        .routes(routes!(put_secret_settings))
        .routes(routes!(list_secret_approvals))
        .routes(routes!(decide_secret_approval))
        .routes(routes!(list_secret_saves))
        .routes(routes!(decide_secret_save))
}

/// A connection's vaults, as kept in `op_connections.vaults`.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredVault {
    id: String,
    name: String,
    enabled: bool,
}

fn vaults_of(c: &Connection) -> Vec<StoredVault> {
    serde_json::from_value(c.vaults.clone()).unwrap_or_default()
}

fn enabled_vault<'a>(vaults: &'a [StoredVault], key: &str) -> Option<&'a StoredVault> {
    vaults
        .iter()
        .filter(|v| v.enabled)
        .find(|v| v.id == key)
        .or_else(|| vaults.iter().filter(|v| v.enabled).find(|v| v.name == key))
}

fn token(c: &Connection) -> Token {
    Token {
        connection: c.id,
        org: Some(c.org_id),
        sealed: c.sealed.clone(),
    }
}

fn connection_body(c: Connection) -> OpConnection {
    let vaults = vaults_of(&c);
    OpConnection {
        id: c.id,
        org: c.org_id,
        label: c.label,
        user: c.user_id,
        write_vault: c.write_vault,
        vaults: vaults
            .into_iter()
            .map(|v| OpVault {
                id: v.id,
                name: v.name,
                enabled: v.enabled,
            })
            .collect(),
        status: if c.status == "broken" {
            ConnectionStatus::Broken
        } else {
            ConnectionStatus::Active
        },
        status_detail: c.status_detail,
        created_at: c.created_at,
    }
}

fn bad(m: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, m)
}

fn user(p: &Principal) -> Result<Uuid, ApiError> {
    p.user().ok_or_else(|| {
        ApiError::new(
            StatusCode::FORBIDDEN,
            "only users manage 1Password connections",
        )
    })
}

/// Which of `wanted` (names or IDs) are among `vaults`, enabled; the write
/// vault must be one of them.
fn choose_vaults(
    seen: &[opd::Vault],
    wanted: Option<&[String]>,
    write: Option<&str>,
) -> Result<(Vec<StoredVault>, Option<String>), ApiError> {
    if let Some(w) = wanted {
        for key in w {
            if !seen.iter().any(|v| &v.id == key || &v.name == key) {
                return Err(bad(format!("the token can't see a vault {key:?}")));
            }
        }
    }
    let vaults: Vec<StoredVault> = seen
        .iter()
        .map(|v| StoredVault {
            id: v.id.clone(),
            name: v.name.clone(),
            enabled: wanted.is_none_or(|w| w.iter().any(|k| *k == v.id || *k == v.name)),
        })
        .collect();
    let write_vault = match write.filter(|w| !w.is_empty()) {
        Some(key) => Some(
            enabled_vault(&vaults, key)
                .ok_or_else(|| bad(format!("the write vault {key:?} must be an enabled vault")))?
                .id
                .clone(),
        ),
        None => None,
    };
    Ok((vaults, write_vault))
}

/// Connect a 1Password service account (§19.4): an org connection (org
/// admins), or a personal one for your own threads and machines.
#[utoipa::path(
    post,
    path = "/v1/orgs/{org}/secrets/connections",
    tag = "secrets",
    operation_id = "connect_onepassword",
    extensions(
        ("x-roles" = json!(["org:member"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(("org" = String, Path, description = "Org ID or name")),
    request_body = ConnectOnePassword,
    responses(
        (status = 201, body = OpConnection),
        (status = 400, body = Problem),
        (status = 403, body = Problem),
        (status = 502, description = "1Password refused the token", body = Problem),
    )
)]
async fn connect_onepassword(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(org): Extension<Resource>,
    Extension(access): Extension<Access>,
    Json(req): Json<ConnectOnePassword>,
) -> Result<(StatusCode, Json<OpConnection>), ApiError> {
    let (i, db) = integrations(&state)?;
    let me = user(&principal)?;
    if !req.personal && !access.has("org:admin") {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "org admins connect the org's 1Password; connect a personal one with personal = true",
        ));
    }
    let id = Uuid::now_v7();
    let connected = i
        .opd()?
        .connect(&Connect {
            connection: id,
            // Read either way; sealed with the org's key only once every
            // node's `opd` reads that.
            org: i.org_sealing().then_some(org.id),
            token: req.token,
        })
        .await
        .map_err(|e| match e {
            OpError::Auth { .. } => bad(e.to_string()),
            e => op_error(e),
        })?;
    let (vaults, write_vault) = choose_vaults(
        &connected.vaults,
        req.vaults.as_deref(),
        req.write_vault.as_deref(),
    )?;
    let label = req
        .label
        .map(|l| l.trim().to_owned())
        .filter(|l| !l.is_empty() && l.len() <= 64)
        .unwrap_or_else(|| "1Password".into());
    let c = Connection {
        id,
        org_id: org.id,
        user_id: req.personal.then_some(me),
        label,
        sealed: connected.sealed,
        vaults: serde_json::to_value(&vaults).expect("serializes"),
        write_vault,
        status: "active".into(),
        status_detail: None,
        created_at: now(),
        updated_at: now(),
    };
    store::add_connection(db, &c, Some(me)).await?;
    Ok((StatusCode::CREATED, Json(connection_body(c))))
}

/// The org's connections, and your personal ones; never tokens.
#[utoipa::path(
    get,
    path = "/v1/orgs/{org}/secrets/connections",
    tag = "secrets",
    operation_id = "list_op_connections",
    extensions(
        ("x-roles" = json!(["org:member"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(("org" = String, Path, description = "Org ID or name")),
    responses((status = 200, body = Vec<OpConnection>))
)]
async fn list_op_connections(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(org): Extension<Resource>,
) -> Result<Json<Vec<OpConnection>>, ApiError> {
    let db = crate::cluster::db(&state)?;
    Ok(Json(
        store::connections(db, org.id, principal.user())
            .await?
            .into_iter()
            .map(connection_body)
            .collect(),
    ))
}

/// A connection of the org the caller may use: the org's, or their own.
async fn usable(
    db: &Db,
    org: Uuid,
    id: Uuid,
    principal: &Principal,
) -> Result<Connection, ApiError> {
    store::connection(db, id)
        .await?
        .filter(|c| c.org_id == org && c.user_id.is_none_or(|u| Some(u) == principal.user()))
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such connection"))
}

/// ... and may manage: org admins the org's, users their own.
async fn managed(
    db: &Db,
    org: Uuid,
    id: Uuid,
    principal: &Principal,
    access: &Access,
) -> Result<Connection, ApiError> {
    let c = usable(db, org, id, principal).await?;
    if c.user_id.is_none() && !access.has("org:admin") {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "org admins manage the org's connections",
        ));
    }
    Ok(c)
}

/// Change which vaults the org may use, and the write vault.
#[utoipa::path(
    patch,
    path = "/v1/orgs/{org}/secrets/connections/{connection}",
    tag = "secrets",
    operation_id = "update_op_connection",
    extensions(
        ("x-roles" = json!(["org:member"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(("org" = String, Path, description = "Org ID or name"), ("connection" = Uuid, Path)),
    request_body = UpdateConnection,
    responses((status = 200, body = OpConnection), (status = 400, body = Problem), (status = 404, body = Problem))
)]
async fn update_op_connection(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(org): Extension<Resource>,
    Extension(access): Extension<Access>,
    Path((_scope, id)): Path<(String, Uuid)>,
    Json(req): Json<UpdateConnection>,
) -> Result<Json<OpConnection>, ApiError> {
    let (i, db) = integrations(&state)?;
    let mut c = managed(db, org.id, id, &principal, &access).await?;
    let seen = match &req.vaults {
        // A change of vaults looks at what the token sees now.
        Some(_) => i.opd()?.vaults(&token(&c)).await.map_err(op_error)?,
        None => vaults_of(&c)
            .into_iter()
            .map(|v| opd::Vault {
                id: v.id,
                name: v.name,
            })
            .collect(),
    };
    let current: Vec<String> = vaults_of(&c)
        .into_iter()
        .filter(|v| v.enabled)
        .map(|v| v.id)
        .collect();
    let write = match &req.write_vault {
        Some(w) => Some(w.clone()),
        None => c.write_vault.clone(),
    };
    let (vaults, write_vault) = choose_vaults(
        &seen,
        Some(req.vaults.as_deref().unwrap_or(&current)),
        write.as_deref(),
    )?;
    c.vaults = serde_json::to_value(&vaults).expect("serializes");
    c.write_vault = write_vault;
    if let Some(l) = req
        .label
        .map(|l| l.trim().to_owned())
        .filter(|l| !l.is_empty())
    {
        c.label = l;
    }
    store::update_connection(db, &c, principal.user()).await?;
    Ok(Json(connection_body(c)))
}

/// Disconnect: its bindings go with it, and machines lose those secrets at
/// their next check (§19.6). Delete the service account in 1Password too.
#[utoipa::path(
    delete,
    path = "/v1/orgs/{org}/secrets/connections/{connection}",
    tag = "secrets",
    operation_id = "disconnect_onepassword",
    extensions(
        ("x-roles" = json!(["org:member"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(("org" = String, Path, description = "Org ID or name"), ("connection" = Uuid, Path)),
    responses((status = 204), (status = 404, body = Problem))
)]
async fn disconnect_onepassword(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(org): Extension<Resource>,
    Extension(access): Extension<Access>,
    Path((_scope, id)): Path<(String, Uuid)>,
) -> Result<StatusCode, ApiError> {
    let db = crate::cluster::db(&state)?;
    managed(db, org.id, id, &principal, &access).await?;
    store::remove_connection(db, id, principal.user()).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The binding picker: items in an enabled vault, by name.
#[utoipa::path(
    get,
    path = "/v1/orgs/{org}/secrets/connections/{connection}/vaults/{vault}/items",
    tag = "secrets",
    operation_id = "list_op_items",
    extensions(
        ("x-roles" = json!(["org:member"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(("org" = String, Path, description = "Org ID or name"), ("connection" = Uuid, Path), ("vault" = String, Path)),
    responses((status = 200, body = Vec<OpItem>), (status = 404, body = Problem))
)]
async fn list_op_items(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(org): Extension<Resource>,
    Path((_scope, id, vault)): Path<(String, Uuid, String)>,
) -> Result<Json<Vec<OpItem>>, ApiError> {
    let (i, db) = integrations(&state)?;
    let c = usable(db, org.id, id, &principal).await?;
    let v = enabled_vault(&vaults_of(&c), &vault)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such enabled vault"))?
        .id
        .clone();
    let items = i
        .opd()?
        .items(&ListItems {
            token: token(&c),
            vault: v,
        })
        .await
        .map_err(op_error)?;
    Ok(Json(
        items
            .into_iter()
            .map(|i| OpItem {
                id: i.id,
                title: i.title,
                category: i.category,
            })
            .collect(),
    ))
}

/// An item's fields, by name, each with its reference.
#[utoipa::path(
    get,
    path = "/v1/orgs/{org}/secrets/connections/{connection}/vaults/{vault}/items/{item}",
    tag = "secrets",
    operation_id = "get_op_item",
    extensions(
        ("x-roles" = json!(["org:member"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(
        ("org" = String, Path, description = "Org ID or name"),
        ("connection" = Uuid, Path),
        ("vault" = String, Path),
        ("item" = String, Path),
    ),
    responses((status = 200, body = OpItemFields), (status = 404, body = Problem))
)]
async fn get_op_item(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(org): Extension<Resource>,
    Path((_scope, id, vault, item)): Path<(String, Uuid, String, String)>,
) -> Result<Json<OpItemFields>, ApiError> {
    let (i, db) = integrations(&state)?;
    let c = usable(db, org.id, id, &principal).await?;
    let v = enabled_vault(&vaults_of(&c), &vault)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such enabled vault"))?
        .clone();
    let f = i
        .opd()?
        .item(&GetItem {
            token: token(&c),
            vault: v.id,
            item,
        })
        .await
        .map_err(op_error)?;
    let title = f.title.clone();
    Ok(Json(OpItemFields {
        fields: f
            .fields
            .into_iter()
            .map(|field| OpField {
                reference: Reference {
                    vault: v.name.clone(),
                    item: title.clone(),
                    section: field.section.clone(),
                    field: field.label.clone(),
                }
                .to_string(),
                id: field.id,
                label: field.label,
                section: field.section,
            })
            .collect(),
        id: f.id,
        title: f.title,
        category: f.category,
    }))
}

fn binding_body(b: store::Binding) -> SecretBinding {
    SecretBinding {
        approval: Approval::parse(&b.approval).unwrap_or_default(),
        name: b.name,
        reference: b.reference,
        connection: b.connection_id,
        created_item: b.created_item,
        last_resolved_at: b.last_resolved_at,
        updated_at: b.updated_at,
    }
}

fn settings_body(s: store::SecretSettings) -> SecretSettings {
    SecretSettings {
        allow_save: s.allow_save,
        save_approval: if s.save_approval == "none" {
            SaveApproval::None
        } else {
            SaveApproval::Always
        },
    }
}

/// The project's secrets: names, sources and when each was last resolved,
/// the names machines need that aren't bound, and its settings. Never values.
#[utoipa::path(
    get,
    path = "/v1/projects/{project}/secrets",
    tag = "secrets",
    operation_id = "list_project_secrets",
    extensions(
        ("x-roles" = json!(["project:viewer"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = Uuid, Path)),
    responses((status = 200, body = ProjectSecrets))
)]
async fn list_project_secrets(
    State(state): State<AppState>,
    Extension(project): Extension<Resource>,
) -> Result<Json<ProjectSecrets>, ApiError> {
    let db = crate::cluster::db(&state)?;
    Ok(Json(ProjectSecrets {
        bindings: store::bindings(db, project.id)
            .await?
            .into_iter()
            .map(binding_body)
            .collect(),
        needed: store::needs(db, project.id)
            .await?
            .into_iter()
            .map(|(name, last_seen)| SecretNeed { name, last_seen })
            .collect(),
        settings: settings_body(store::secret_settings(db, project.id).await?),
    }))
}

fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

fn env_var(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Bind a name to a 1Password field (§19.5). The field must exist; its value
/// isn't read.
#[utoipa::path(
    put,
    path = "/v1/projects/{project}/secrets/{name}",
    tag = "secrets",
    operation_id = "bind_secret",
    extensions(
        ("x-roles" = json!(["project:owner"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = Uuid, Path), ("name" = String, Path)),
    request_body = BindSecret,
    responses((status = 200, body = SecretBinding), (status = 400, body = Problem), (status = 404, body = Problem))
)]
async fn bind_secret(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(project): Extension<Resource>,
    Path((_scope, name)): Path<(Uuid, String)>,
    Json(req): Json<BindSecret>,
) -> Result<Json<SecretBinding>, ApiError> {
    let (i, db) = integrations(&state)?;
    if !valid_name(&name) {
        return Err(bad("names are 1-64 letters, digits, _, - and ."));
    }
    let r: Reference = req.reference.parse().map_err(bad)?;
    let candidates: Vec<Connection> = match req.connection {
        Some(id) => vec![usable(db, project.org, id, &principal).await?],
        None => store::connections(db, project.org, None)
            .await?
            .into_iter()
            .filter(|c| enabled_vault(&vaults_of(c), &r.vault).is_some())
            .collect(),
    };
    let c = match &candidates[..] {
        [c] => c.clone(),
        [] => {
            return Err(bad(format!(
                "no connection of the org has a vault {:?} enabled",
                r.vault
            )));
        }
        _ => {
            return Err(bad(
                "several connections have that vault: name one with connection",
            ));
        }
    };
    let vault = enabled_vault(&vaults_of(&c), &r.vault)
        .ok_or_else(|| {
            bad(format!(
                "vault {:?} isn't enabled on that connection",
                r.vault
            ))
        })?
        .clone();
    let fields = i
        .opd()?
        .item(&GetItem {
            token: token(&c),
            vault: vault.id,
            item: r.item.clone(),
        })
        .await
        .map_err(op_error)?;
    let has_field = fields.fields.iter().any(|f| {
        (f.id == r.field || f.label == r.field)
            && r.section
                .as_ref()
                .is_none_or(|s| f.section.as_ref() == Some(s))
    });
    if !has_field {
        return Err(bad(format!("item {:?} has no field {:?}", r.item, r.field)));
    }
    let b = store::bind(
        db,
        &store::NewBinding {
            org: project.org,
            project: project.id,
            name: &name,
            connection: c.id,
            reference: &r.to_string(),
            approval: req.approval.as_str(),
            created_item: false,
            by: principal.user(),
        },
    )
    .await?;
    Ok(Json(binding_body(b)))
}

#[utoipa::path(
    delete,
    path = "/v1/projects/{project}/secrets/{name}",
    tag = "secrets",
    operation_id = "unbind_secret",
    extensions(
        ("x-roles" = json!(["project:owner"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = Uuid, Path), ("name" = String, Path)),
    responses((status = 204), (status = 404, body = Problem))
)]
async fn unbind_secret(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(project): Extension<Resource>,
    Path((_scope, name)): Path<(Uuid, String)>,
) -> Result<StatusCode, ApiError> {
    let db = crate::cluster::db(&state)?;
    if store::unbind(db, project.org, project.id, &name, principal.user()).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::new(StatusCode::NOT_FOUND, "no such binding"))
    }
}

/// `[secrets]` for the project (§19.7): whether agents may save, and whether
/// a save waits for approval.
#[utoipa::path(
    put,
    path = "/v1/projects/{project}/secret-settings",
    tag = "secrets",
    operation_id = "put_secret_settings",
    extensions(
        ("x-roles" = json!(["project:owner"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = Uuid, Path)),
    request_body = SecretSettings,
    responses((status = 200, body = SecretSettings))
)]
async fn put_secret_settings(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(project): Extension<Resource>,
    Json(req): Json<SecretSettings>,
) -> Result<Json<SecretSettings>, ApiError> {
    let db = crate::cluster::db(&state)?;
    let row = store::SecretSettings {
        allow_save: req.allow_save,
        save_approval: match req.save_approval {
            SaveApproval::Always => "always",
            SaveApproval::None => "none",
        }
        .into(),
    };
    store::put_secret_settings(db, project.org, project.id, &row, principal.user()).await?;
    Ok(Json(settings_body(row)))
}

fn approval_body(a: store::ApprovalRow) -> SecretApproval {
    SecretApproval {
        id: a.id,
        name: a.name,
        machine: a.machine_id,
        status: match a.status.as_str() {
            "approved" => ApprovalStatus::Approved,
            "denied" => ApprovalStatus::Denied,
            _ => ApprovalStatus::Pending,
        },
        created_at: a.created_at,
    }
}

/// Machines waiting for a binding's approval.
#[utoipa::path(
    get,
    path = "/v1/projects/{project}/secret-approvals",
    tag = "secrets",
    operation_id = "list_secret_approvals",
    extensions(
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = Uuid, Path)),
    responses((status = 200, body = Vec<SecretApproval>))
)]
async fn list_secret_approvals(
    State(state): State<AppState>,
    Extension(project): Extension<Resource>,
) -> Result<Json<Vec<SecretApproval>>, ApiError> {
    let db = crate::cluster::db(&state)?;
    Ok(Json(
        store::approvals(db, project.id, true)
            .await?
            .into_iter()
            .map(approval_body)
            .collect(),
    ))
}

/// Approve or deny a machine's use of a binding. People only: never the
/// thread whose machine asks (§18.6).
#[utoipa::path(
    post,
    path = "/v1/projects/{project}/secret-approvals/{approval}",
    tag = "secrets",
    operation_id = "decide_secret_approval",
    extensions(
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = Uuid, Path), ("approval" = Uuid, Path)),
    request_body = Decide,
    responses((status = 200, body = SecretApproval), (status = 404, body = Problem))
)]
async fn decide_secret_approval(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(project): Extension<Resource>,
    Path((_scope, id)): Path<(Uuid, Uuid)>,
    Json(req): Json<Decide>,
) -> Result<Json<SecretApproval>, ApiError> {
    let db = crate::cluster::db(&state)?;
    let me = principal
        .user()
        .ok_or_else(|| ApiError::new(StatusCode::FORBIDDEN, "approvals need a person"))?;
    store::decide_approval(db, project.org, project.id, id, req.approve, me)
        .await?
        .map(|a| Json(approval_body(a)))
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such approval"))
}

fn save_body(s: store::Save) -> SecretSave {
    SecretSave {
        id: s.id,
        name: s.name,
        kind: s.kind,
        host: s.host,
        command: s.command,
        connection: s.connection_id,
        vault: s.vault,
        title: s.title,
        replace: s.replace,
        bind: s.bind,
        status: match s.status.as_str() {
            "queued" => SaveStatus::Queued,
            "saved" => SaveStatus::Saved,
            "failed" => SaveStatus::Failed,
            "rejected" => SaveStatus::Rejected,
            _ => SaveStatus::PendingApproval,
        },
        reference: s.reference,
        error: s.error,
        machine: s.machine_id,
        thread: s.thread_id,
        acting_as: s.acting_as,
        created_at: s.created_at,
        saved_at: s.saved_at,
    }
}

/// What agents saved, newest first: the approval cards (§19.7).
#[utoipa::path(
    get,
    path = "/v1/projects/{project}/secret-saves",
    tag = "secrets",
    operation_id = "list_secret_saves",
    extensions(
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = Uuid, Path)),
    responses((status = 200, body = Vec<SecretSave>))
)]
async fn list_secret_saves(
    State(state): State<AppState>,
    Extension(project): Extension<Resource>,
) -> Result<Json<Vec<SecretSave>>, ApiError> {
    let db = crate::cluster::db(&state)?;
    Ok(Json(
        store::saves(db, project.id)
            .await?
            .into_iter()
            .map(save_body)
            .collect(),
    ))
}

/// Approve a pending save, optionally renamed or sent to another enabled
/// vault of its connection, or reject it (its value is dropped).
#[utoipa::path(
    post,
    path = "/v1/projects/{project}/secret-saves/{save}",
    tag = "secrets",
    operation_id = "decide_secret_save",
    extensions(
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = Uuid, Path), ("save" = Uuid, Path)),
    request_body = DecideSave,
    responses((status = 200, body = SecretSave), (status = 400, body = Problem), (status = 409, body = Problem))
)]
async fn decide_secret_save(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(project): Extension<Resource>,
    Path((_scope, id)): Path<(Uuid, Uuid)>,
    Json(req): Json<DecideSave>,
) -> Result<Json<SecretSave>, ApiError> {
    let db = crate::cluster::db(&state)?;
    let me = principal
        .user()
        .ok_or_else(|| ApiError::new(StatusCode::FORBIDDEN, "approvals need a person"))?;
    let s = store::get_save(db, id)
        .await?
        .filter(|s| s.project_id == project.id)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such save"))?;
    let name = match &req.name {
        Some(n) if !env_var(n) => return Err(bad("names are letters, digits and _")),
        Some(n) => n.clone(),
        None => s.name.clone(),
    };
    let vault = match &req.vault {
        Some(key) => {
            let c = store::connection(db, s.connection_id)
                .await?
                .ok_or_else(|| ApiError::new(StatusCode::CONFLICT, "its connection is gone"))?;
            enabled_vault(&vaults_of(&c), key)
                .ok_or_else(|| bad(format!("{key:?} isn't an enabled vault of its connection")))?
                .id
                .clone()
        }
        None => s.vault.clone(),
    };
    let project_name = anastro_db::orgs::get_project(db, project.id)
        .await?
        .map(|p| p.name)
        .unwrap_or_default();
    let title = format!("{project_name} · {name}");
    if !store::decide_save(
        db,
        project.org,
        id,
        &store::SaveDecision {
            approve: req.approve,
            name: &name,
            title: &title,
            vault: &vault,
            by: me,
        },
    )
    .await?
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "the save isn't waiting for approval",
        ));
    }
    let s = store::get_save(db, id).await?.expect("just decided");
    Ok(Json(save_body(s)))
}

fn save_context(id: Uuid) -> String {
    format!("secret_save:{id}")
}

/// An agent saving a secret through its machine (§19.7). It's queued: for
/// approval, then for the writer, which retries with backoff.
pub(super) async fn save(
    i: &Integrations,
    db: &Db,
    m: &MachineContext,
    req: SaveSecret,
) -> Result<SecretSaved, ApiError> {
    i.opd()?;
    let forbidden = |s: &str| ApiError::new(StatusCode::FORBIDDEN, s);
    if !env_var(&req.name) || req.name.len() > 64 {
        return Err(bad(
            "names are 1-64 letters, digits and _, not starting with a digit",
        ));
    }
    let kind = ItemKind::parse(&req.kind)
        .ok_or_else(|| bad("kind is api-credential, password, secure-note or document"))?;
    if req.value.is_empty() || req.value.len() > 64 << 10 {
        return Err(bad("the value is empty or larger than 64 KiB"));
    }
    let settings = store::secret_settings(db, m.project_id).await?;
    if !settings.allow_save {
        return Err(forbidden("saving secrets is turned off for this project"));
    }
    if store::project_rank(db, m.acting_as, m.project_id).await? < 2 {
        return Err(forbidden(
            "saving secrets needs the acting-as user to be a project editor",
        ));
    }
    let connections = store::connections(db, m.org_id, Some(m.acting_as)).await?;
    let c = connections
        .iter()
        .filter(|c| c.status == "active" && c.write_vault.is_some())
        .min_by_key(|c| c.user_id.is_some())
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::CONFLICT,
                "saving is disabled: no 1Password connection of the org has a write vault",
            )
        })?;
    let vault_id = c.write_vault.clone().expect("filtered");
    let vault_name = vaults_of(c)
        .into_iter()
        .find(|v| v.id == vault_id)
        .map_or(vault_id.clone(), |v| v.name);
    if req.replace
        && !store::created_items(db, m.project_id)
            .await?
            .iter()
            .any(|(n, _, _)| *n == req.name)
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "--replace only replaces items Anastro created for this project; none has that name",
        ));
    }
    let pending = settings.save_approval != "none" || req.replace;
    let id = Uuid::now_v7();
    let sealed = i.seal(m.org_id, &save_context(id), &req.value);
    let title = format!("{} · {}", m.project_name, req.name);
    let reference = format!("op://{vault_name}/{title}/{}", kind.field());
    store::add_save(
        db,
        m.org_id,
        &store::Save {
            id,
            project_id: m.project_id,
            machine_id: Some(m.id),
            thread_id: m.thread_id,
            acting_as: m.acting_as,
            name: req.name.clone(),
            kind: kind.as_str().into(),
            host: req.host,
            command: req.command.map(|c| c.chars().take(1000).collect()),
            connection_id: c.id,
            vault: vault_id,
            title,
            replace: req.replace,
            bind: req.bind,
            wrapped_dek: Some(sealed.wrapped_dek),
            ciphertext: Some(sealed.ciphertext),
            status: if pending {
                "pending_approval"
            } else {
                "queued"
            }
            .into(),
            item_id: None,
            reference: Some(reference.clone()),
            attempts: 0,
            error: None,
            created_at: now(),
            saved_at: None,
        },
    )
    .await?;
    Ok(SecretSaved {
        id,
        message: format!(
            "saved {} → {reference}{}",
            req.name,
            if pending { " (pending approval)" } else { "" }
        ),
        name: req.name,
        reference,
        pending_approval: pending,
    })
}

/// Write the next queued save to 1Password. Whether there was one.
pub(super) async fn write_next(i: &Arc<Integrations>, db: &Db) -> Result<bool, ApiError> {
    let Some(s) = store::claim_save(db).await? else {
        return Ok(false);
    };
    let fail = |e: String| SaveFailure(e, None);
    let backoff = || Some(now() + time::Duration::seconds(30 << s.attempts.max(0)));
    // A value or token this node's keys don't open yet: while a key is
    // rotated (§8.7), a node not yet holding the new one. Another try later,
    // here or on a node that does, before giving the save up.
    let unopened = |e: String| {
        if s.attempts < 6 {
            SaveFailure(e, backoff())
        } else {
            SaveFailure(e, None)
        }
    };
    let outcome: Result<opd::Saved, SaveFailure> = async {
        let c = store::connection(db, s.connection_id)
            .await?
            .ok_or_else(|| fail("its connection is gone".into()))?;
        let (Some(w), Some(ct)) = (&s.wrapped_dek, &s.ciphertext) else {
            return Err(fail("its value is gone".into()));
        };
        let value: String = i
            .open(c.org_id, &save_context(s.id), w, ct)
            .map_err(|e| unopened(e.to_string()))?;
        let ctx = match s.machine_id {
            Some(m) => store::machine_context(db, m).await?,
            None => None,
        };
        let project = anastro_db::orgs::get_project(db, s.project_id)
            .await?
            .map(|p| p.name)
            .unwrap_or_default();
        let mut tags = vec!["anastro".to_owned(), format!("project:{project}")];
        if let Some(m) = &ctx {
            tags.push(format!("machine:{}", m.name));
        }
        if let Some(t) = s.thread_id {
            tags.push(format!("thread:{t}"));
        }
        let replace = if s.replace {
            store::created_items(db, s.project_id)
                .await?
                .into_iter()
                .rfind(|(n, _, v)| *n == s.name && *v == s.vault)
                .map(|(_, item, _)| item)
        } else {
            None
        };
        let notes = format!(
            "Saved by Anastro{} acting as user {} at {}.",
            s.thread_id
                .map(|t| format!(" for thread {t}"))
                .unwrap_or_default(),
            s.acting_as,
            now()
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap_or_default(),
        );
        let kind = ItemKind::parse(&s.kind).unwrap_or(ItemKind::Password);
        match i
            .opd()
            .map_err(|e| fail(e.to_string()))?
            .save(&opd::Save {
                token: token(&c),
                vault: s.vault.clone(),
                title: s.title.clone(),
                kind,
                value,
                host: s.host.clone(),
                tags,
                notes: Some(notes),
                replace,
            })
            .await
        {
            Ok(saved) => Ok(saved),
            Err(OpError::RateLimited { retry_after }) => Err(SaveFailure(
                "1Password is rate-limiting writes".into(),
                Some(now() + time::Duration::seconds(retry_after as i64)),
            )),
            Err(e @ OpError::Auth { .. }) => {
                store::set_connection_status(db, c.id, Some(&e.to_string())).await?;
                Err(fail(e.to_string()))
            }
            Err(e) if e.is_unopened() => Err(unopened(e.to_string())),
            Err(e @ (OpError::NotFound { .. } | OpError::Invalid { .. })) => {
                Err(fail(e.to_string()))
            }
            Err(e) if s.attempts < 6 => Err(SaveFailure(e.to_string(), backoff())),
            Err(e) => Err(fail(e.to_string())),
        }
    }
    .await;
    let org = anastro_db::orgs::get_project(db, s.project_id)
        .await?
        .map(|p| p.org_id)
        .unwrap_or_default();
    match outcome {
        Ok(saved) => {
            store::saved(db, org, &s, &saved.id, &saved.reference).await?;
            tracing::info!(save = %s.id, name = s.name, "saved a secret to 1Password");
        }
        Err(SaveFailure(e, retry)) => {
            tracing::warn!(save = %s.id, name = s.name, error = e, retry = retry.is_some(), "saving a secret");
            store::save_failed(db, s.id, &e, retry).await?;
        }
    }
    Ok(true)
}

/// Why a save wasn't written, and when to try again (never, without).
struct SaveFailure(String, Option<time::OffsetDateTime>);

impl From<sqlx::Error> for SaveFailure {
    fn from(e: sqlx::Error) -> Self {
        Self(e.to_string(), Some(now() + time::Duration::seconds(30)))
    }
}

/// Where one declared or bound secret goes.
struct Wanted {
    name: String,
    target: SecretTarget,
}

fn target(d: &DeclaredSecret) -> Result<SecretTarget, String> {
    match (&d.path, &d.env) {
        (Some(path), _) => {
            let ok = !path.is_empty()
                && !path.starts_with('/')
                && !path
                    .split('/')
                    .any(|p| p.is_empty() || p == "." || p == "..")
                && path != ".dwfs.toml";
            if !ok {
                return Err(format!("path {path:?} must be inside the workspace"));
            }
            let mode = match &d.mode {
                Some(m) => u32::from_str_radix(m.trim_start_matches("0o"), 8)
                    .ok()
                    .filter(|m| *m <= 0o777)
                    .ok_or_else(|| format!("mode {m:?} isn't octal"))?,
                None => 0o600,
            };
            Ok(SecretTarget::File {
                path: path.clone(),
                mode,
            })
        }
        (None, env) => {
            let var = env.clone().unwrap_or_else(|| d.name.clone());
            if !env_var(&var) {
                return Err(format!("{var:?} isn't an environment variable name"));
            }
            Ok(SecretTarget::Env { var })
        }
    }
}

/// What machine `m` is given at a start or resume (§19.6): its declared
/// secrets and the project's other bindings, each checked (binding, acting-as
/// user still a member, approval) and resolved through `opd`.
pub(super) async fn machine_secrets(
    i: &Integrations,
    db: &Db,
    m: &MachineContext,
    req: &SecretsRequest,
    env: BTreeMap<String, String>,
) -> Result<MachineSecrets, ApiError> {
    let mut withheld = Vec::new();
    let rank = store::project_rank(db, m.acting_as, m.project_id).await?;
    let mut out = MachineSecrets {
        version: String::new(),
        unchanged: false,
        env,
        secrets: Vec::new(),
        withheld: Vec::new(),
        recheck_secs: 30,
    };
    if rank == 0 {
        out.version = "revoked".into();
        out.env.clear();
        out.withheld = req
            .declared
            .iter()
            .map(|d| Withheld {
                name: d.name.clone(),
                reason: WithheldReason::Denied,
                detail: "the machine's acting-as user is no longer a member of its project".into(),
            })
            .collect();
        out.unchanged = req.have.as_deref() == Some("revoked");
        return Ok(out);
    }
    let bindings: HashMap<String, store::Binding> = store::bindings(db, m.project_id)
        .await?
        .into_iter()
        .map(|b| (b.name.clone(), b))
        .collect();
    let mut wanted: Vec<Wanted> = Vec::new();
    let mut unbound = Vec::new();
    for d in &req.declared {
        match target(d) {
            Ok(target) if bindings.contains_key(&d.name) => wanted.push(Wanted {
                name: d.name.clone(),
                target,
            }),
            Ok(_) => {
                unbound.push(d.name.clone());
                withheld.push(Withheld {
                    name: d.name.clone(),
                    reason: WithheldReason::Unbound,
                    detail: format!(
                        "this project needs {}: bind it with `anastroctl project secret bind --project {} {} op://…`",
                        d.name, m.project_name, d.name
                    ),
                });
            }
            Err(detail) => withheld.push(Withheld {
                name: d.name.clone(),
                reason: WithheldReason::Denied,
                detail,
            }),
        }
    }
    // Bound but not declared (saved with --bind, say): an env var by its name.
    let mut extra: Vec<&store::Binding> = bindings
        .values()
        .filter(|b| !req.declared.iter().any(|d| d.name == b.name) && env_var(&b.name))
        .collect();
    extra.sort_by(|a, b| a.name.cmp(&b.name));
    wanted.extend(extra.into_iter().map(|b| Wanted {
        name: b.name.clone(),
        target: SecretTarget::Env {
            var: b.name.clone(),
        },
    }));
    store::note_needs(db, m.project_id, m.id, &unbound).await?;

    let connections: HashMap<Uuid, Connection> =
        store::connections(db, m.org_id, Some(m.acting_as))
            .await?
            .into_iter()
            .map(|c| (c.id, c))
            .collect();
    let mut ready: Vec<(&Wanted, &store::Binding, &Connection)> = Vec::new();
    let mut incomplete = false;
    for w in &wanted {
        let b = &bindings[&w.name];
        let Some(c) = connections.get(&b.connection_id) else {
            withheld.push(Withheld {
                name: w.name.clone(),
                reason: WithheldReason::Denied,
                detail: "bound to a personal connection of another user".into(),
            });
            continue;
        };
        if c.status == "broken" {
            withheld.push(Withheld {
                name: w.name.clone(),
                reason: WithheldReason::Unavailable,
                detail: format!(
                    "the 1Password connection {:?} is broken: reconnect it",
                    c.label
                ),
            });
            continue;
        }
        let boot = match b.approval.as_str() {
            "first-use" => Some(None),
            "every-use" => Some(Some(req.boot)),
            _ => None,
        };
        if let Some(boot) = boot {
            let a = store::approval(db, m.project_id, &w.name, m.id, boot).await?;
            match a.status.as_str() {
                "approved" => {}
                "denied" => {
                    withheld.push(Withheld {
                        name: w.name.clone(),
                        reason: WithheldReason::Denied,
                        detail: "a project editor denied it for this machine".into(),
                    });
                    continue;
                }
                _ => {
                    incomplete = true;
                    out.recheck_secs = 5;
                    withheld.push(Withheld {
                        name: w.name.clone(),
                        reason: WithheldReason::Approval,
                        detail: format!(
                            "waiting for a project editor to approve it (approval {})",
                            a.id
                        ),
                    });
                    continue;
                }
            }
        }
        ready.push((w, b, c));
    }

    let mut hash = Sha256::new();
    hash.update(
        store::secrets_state(db, m.project_id, m.id)
            .await?
            .as_bytes(),
    );
    hash.update(serde_json::to_vec(&req.declared).expect("serializes"));
    hash.update(serde_json::to_vec(&out.env).expect("serializes"));
    hash.update(m.acting_as.as_bytes());
    hash.update(req.boot.as_bytes());
    let version = data_encoding::HEXLOWER.encode(&hash.finalize()[..16]);
    if !incomplete && req.have.as_deref() == Some(version.as_str()) {
        out.version = version;
        out.unchanged = true;
        out.env.clear();
        return Ok(out);
    }

    let mut by_connection: HashMap<Uuid, Vec<String>> = HashMap::new();
    for (_, b, c) in &ready {
        by_connection
            .entry(c.id)
            .or_default()
            .push(b.reference.clone());
    }
    let opd = i.opd()?;
    let mut values: HashMap<(Uuid, String), Result<String, String>> = HashMap::new();
    for (cid, refs) in by_connection {
        let c = &connections[&cid];
        match opd
            .resolve(&Resolve {
                token: token(c),
                references: refs.clone(),
            })
            .await
        {
            Ok(r) => {
                for (k, v) in r.values {
                    values.insert((cid, k), Ok(v));
                }
                for (k, e) in r.errors {
                    values.insert((cid, k), Err(e));
                }
            }
            Err(e) => {
                if let OpError::Auth { .. } = e {
                    store::set_connection_status(db, cid, Some(&e.to_string())).await?;
                }
                for k in refs {
                    values.insert((cid, k), Err(e.to_string()));
                }
            }
        }
    }
    let mut resolved = Vec::new();
    for (w, b, c) in ready {
        match values.remove(&(c.id, b.reference.clone())) {
            Some(Ok(value)) => {
                resolved.push(w.name.clone());
                out.secrets.push(SecretValue {
                    name: w.name.clone(),
                    value,
                    target: w.target.clone(),
                });
            }
            Some(Err(e)) => {
                incomplete = true;
                withheld.push(Withheld {
                    name: w.name.clone(),
                    reason: WithheldReason::Unavailable,
                    detail: e,
                });
            }
            None => {}
        }
    }
    store::touch_resolved(db, m.project_id, &resolved).await?;
    tracing::info!(machine = %m.id, delivered = out.secrets.len(), withheld = withheld.len(), "resolved a machine's secrets");
    out.version = if incomplete {
        format!("incomplete:{}", Uuid::now_v7())
    } else {
        version
    };
    out.withheld = withheld;
    Ok(out)
}
