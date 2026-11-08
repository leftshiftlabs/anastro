//! Cedar policies generated from each operation's `x-roles` (§5.3, §18.5).
//!
//! The committed copies in `api/policies/` are written by `cargo xtask codegen`
//! so authorization changes show up in review; `apid` generates the same text at
//! startup from the same spec.

use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use anyhow::{Context as _, bail};
use axum::http::Method;
use cedar_policy::{
    Authorizer, Context, Decision, Entities, Entity, EntityId, EntityTypeName, EntityUid,
    PolicySet, Request, Schema, ValidationMode, Validator,
};
use utoipa::openapi::OpenApi;

use super::Principal;

/// Anyone, including unauthenticated callers.
pub const PUBLIC: &str = "public";
/// Any signed-in user, whatever their roles.
pub const AUTHENTICATED: &str = "authenticated";
/// Roles that can appear in `x-roles`, each with the role it implies.
pub const ROLES: &[(&str, Option<&str>)] = &[
    ("cluster:admin", Some("cluster:operator")),
    ("cluster:operator", Some("cluster:viewer")),
    ("cluster:viewer", None),
    ("node", None),
    // Thread tokens (§18.6), only where an operation lists it.
    ("thread", None),
    // The agents sidecar on this node (§14.9).
    ("agents", None),
];

fn header(source: &str) -> String {
    format!("// Generated from the x-roles in {source} by `cargo xtask codegen`. Do not edit.\n")
}

#[derive(Debug, Clone)]
pub struct Operation {
    pub id: String,
    pub method: Method,
    pub path: String,
    pub roles: Vec<String>,
}

/// Every operation in the spec. Fails on a missing `operationId` or `x-roles`, or a
/// role nobody can hold: deny by default is enforced here, at build time.
pub fn operations(spec: &OpenApi) -> anyhow::Result<Vec<Operation>> {
    let value = serde_json::to_value(spec)?;
    let mut ops = Vec::new();
    let mut problems = Vec::new();
    for (path, item) in value["paths"].as_object().into_iter().flatten() {
        for (method, op) in item.as_object().into_iter().flatten() {
            let name = format!("{} {path}", method.to_uppercase());
            let Some(id) = op["operationId"].as_str() else {
                problems.push(format!("{name}: no operationId"));
                continue;
            };
            let Some(roles) = op["x-roles"].as_array() else {
                problems.push(format!("{name}: no x-roles"));
                continue;
            };
            let roles: Vec<String> = roles
                .iter()
                .filter_map(|r| r.as_str().map(str::to_owned))
                .collect();
            if roles.is_empty() {
                problems.push(format!("{name}: empty x-roles"));
            }
            for role in &roles {
                if role != PUBLIC && role != AUTHENTICATED && !ROLES.iter().any(|(r, _)| r == role)
                {
                    problems.push(format!("{name}: unknown role {role:?}"));
                }
            }
            ops.push(Operation {
                id: id.to_owned(),
                method: Method::from_str(&method.to_uppercase())?,
                path: path.clone(),
                roles,
            });
        }
    }
    let mut seen = HashSet::new();
    for op in &ops {
        if !seen.insert(&op.id) {
            problems.push(format!("duplicate operationId {:?}", op.id));
        }
    }
    if !problems.is_empty() {
        bail!("invalid operations:\n  {}", problems.join("\n  "));
    }
    ops.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(ops)
}

pub fn policies(ops: &[Operation], source: &str) -> String {
    let mut out = header(source);
    for op in ops {
        for role in &op.roles {
            let principal = match role.as_str() {
                PUBLIC => "principal".to_owned(),
                AUTHENTICATED => "principal is User".to_owned(),
                role => format!("principal in Role::{role:?}"),
            };
            out += &format!(
                "\n@id({:?})\npermit ({principal}, action == Action::{:?}, resource);\n",
                format!("{}:{role}", op.id),
                op.id
            );
        }
    }
    out
}

pub fn schema(ops: &[Operation], source: &str) -> String {
    let actions: Vec<String> = ops.iter().map(|op| format!("{:?}", op.id)).collect();
    format!(
        "{}
entity Role in [Role];
entity User in [Role];
entity Node in [Role];
entity Operator in [Role];
entity Thread in [Role];
entity Agents in [Role];
entity Anonymous;
entity Cluster;

action {} appliesTo {{
  principal: [User, Node, Operator, Thread, Agents, Anonymous],
  resource: [Cluster],
}};
",
        header(source),
        actions.join(",\n  ")
    )
}

pub struct Policies {
    set: PolicySet,
    schema: Schema,
    roles: Vec<Entity>,
    routes: HashMap<(Method, String), String>,
    authorizer: Authorizer,
}

impl Policies {
    pub fn from_spec(spec: &OpenApi) -> anyhow::Result<Self> {
        let ops = operations(spec)?;
        let (schema, _) =
            Schema::from_cedarschema_str(&schema(&ops, "")).context("cedar schema")?;
        let set = PolicySet::from_str(&policies(&ops, "")).context("cedar policies")?;
        let result = Validator::new(schema.clone()).validate(&set, ValidationMode::Strict);
        if !result.validation_passed() {
            bail!("cedar policies don't validate: {result}");
        }
        let roles = ROLES
            .iter()
            .map(|(role, implies)| {
                Entity::new_no_attrs(
                    uid("Role", role),
                    implies.iter().map(|r| uid("Role", r)).collect(),
                )
            })
            .collect();
        let routes = ops
            .into_iter()
            .map(|op| ((op.method, op.path), op.id))
            .collect();
        Ok(Self {
            set,
            schema,
            roles,
            routes,
            authorizer: Authorizer::new(),
        })
    }

    /// The operation served at a route template (`/v1/devices/{id}`).
    pub fn operation(&self, method: &Method, path: &str) -> Option<&str> {
        self.routes
            .get(&(method.clone(), path.to_owned()))
            .map(String::as_str)
    }

    pub fn allows(&self, principal: &Principal, operation: &str) -> bool {
        let (who, entity) = match principal {
            Principal::Anonymous => (uid("Anonymous", "anonymous"), None),
            Principal::User {
                id, cluster_role, ..
            } => {
                let who = uid("User", &id.to_string());
                let parents = cluster_role.iter().map(|r| uid("Role", r)).collect();
                (who.clone(), Some(Entity::new_no_attrs(who, parents)))
            }
            Principal::Node { name } => {
                let who = uid("Node", name);
                let parents = HashSet::from([uid("Role", "node")]);
                (who.clone(), Some(Entity::new_no_attrs(who, parents)))
            }
            Principal::Operator { key } => {
                let who = uid("Operator", key);
                let parents = HashSet::from([uid("Role", "cluster:admin")]);
                (who.clone(), Some(Entity::new_no_attrs(who, parents)))
            }
            Principal::Thread { id, .. } => {
                let who = uid("Thread", &id.to_string());
                let parents = HashSet::from([uid("Role", "thread")]);
                (who.clone(), Some(Entity::new_no_attrs(who, parents)))
            }
            Principal::Agents => {
                let who = uid("Agents", "agents");
                let parents = HashSet::from([uid("Role", "agents")]);
                (who.clone(), Some(Entity::new_no_attrs(who, parents)))
            }
        };
        let entities = match Entities::from_entities(
            self.roles.iter().cloned().chain(entity),
            Some(&self.schema),
        ) {
            Ok(e) => e,
            Err(e) => {
                tracing::error!(error = %e, "building cedar entities");
                return false;
            }
        };
        let request = match Request::new(
            who,
            uid("Action", operation),
            uid("Cluster", "cluster"),
            Context::empty(),
            Some(&self.schema),
        ) {
            Ok(r) => r,
            Err(e) => {
                tracing::error!(error = %e, operation, "building cedar request");
                return false;
            }
        };
        self.authorizer
            .is_authorized(&request, &self.set, &entities)
            .decision()
            == Decision::Allow
    }
}

fn uid(kind: &str, id: &str) -> EntityUid {
    EntityUid::from_type_name_and_id(
        EntityTypeName::from_str(kind).expect("valid entity type"),
        EntityId::new(id),
    )
}
