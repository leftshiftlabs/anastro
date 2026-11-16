//! Cedar policies generated from each operation's `x-roles` (§5.3, §18.5).
//!
//! The committed copies in `api/policies/` are written by `cargo xtask codegen`
//! so authorization changes show up in review; `apid` generates the same text at
//! startup from the same spec.
//!
//! Cluster roles are `Role` entities the principal is in. Org and project
//! roles are `Group` entities, one per role per org or project, built for the
//! request's resource: the principal is in the group of the role it holds
//! there, each group is in the next lesser role's, and an org's admins are in
//! its projects' owners. The resource names its groups in attributes
//! (`org_admin`, `project_editor`), so `x-roles = ["project:editor"]`
//! becomes `principal in resource.project_editor`, for users and service
//! accounts.
//!
//! `thread` next to scoped roles admits thread tokens on the same terms
//! (§18.6): a thread is in the groups of the project roles its acting-as user
//! holds, in its own project only, and never in an org's. Without an
//! `x-resource`, `thread` admits any thread, and the handler decides.

use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use anyhow::{Context as _, bail};
use axum::http::Method;
use cedar_policy::{
    Authorizer, Context, Decision, Entities, Entity, EntityId, EntityTypeName, EntityUid,
    PolicySet, Request, RestrictedExpression, Schema, ValidationMode, Validator,
};
use utoipa::openapi::OpenApi;

use super::Principal;
use super::resource::{Access, Kind, ORG_ROLE_OWNING_PROJECTS, Resource, SCOPED_ROLES};

/// Anyone, including unauthenticated callers.
pub const PUBLIC: &str = "public";
/// Any signed-in user or service account, whatever their roles.
pub const AUTHENTICATED: &str = "authenticated";
/// Thread tokens (§18.6).
pub const THREAD: &str = "thread";
/// Cluster and machine roles that can appear in `x-roles`, each with the role
/// it implies. Org and project roles are [`SCOPED_ROLES`].
pub const ROLES: &[(&str, Option<&str>)] = &[
    ("cluster:admin", Some("cluster:operator")),
    ("cluster:operator", Some("cluster:viewer")),
    ("cluster:viewer", None),
    ("node", None),
    ("runner", None),
    // Thread tokens (§18.6), only where an operation lists it: with an
    // x-resource, as their acting-as user in their own project.
    ("thread", None),
    // The agents sidecar on this node (§14.9).
    ("agents", None),
];

/// Hand-written rules for the cluster API, added to the generated ones and
/// validated with them (§18.5).
pub const CLUSTER_RULES: &str = include_str!("cluster.rules.cedar");

fn header(source: &str) -> String {
    format!("// Generated from the x-roles in {source} by `cargo xtask codegen`. Do not edit.\n")
}

/// Where an operation's `x-resource` key comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Path(String),
    Query(String),
    Body(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceSpec {
    pub kind: Kind,
    pub from: Source,
}

#[derive(Debug, Clone)]
pub struct Operation {
    pub id: String,
    pub method: Method,
    pub path: String,
    pub roles: Vec<String>,
    /// The resource it acts on (`x-resource`); `None` acts on the cluster.
    pub resource: Option<ResourceSpec>,
}

impl Operation {
    fn entity_type(&self) -> &'static str {
        self.resource
            .as_ref()
            .map_or("Cluster", |r| r.kind.entity_type())
    }
}

fn scoped(role: &str) -> bool {
    SCOPED_ROLES.iter().any(|(r, _)| *r == role)
}

/// `org:admin` → `org_admin`, the resource attribute naming its group.
fn attr(role: &str) -> String {
    role.replace(':', "_")
}

fn parse_resource(value: &serde_json::Value) -> Result<ResourceSpec, String> {
    let kind = value["kind"]
        .as_str()
        .ok_or("x-resource has no kind")?
        .parse::<Kind>()?;
    let sources: Vec<Source> = [
        ("path", Source::Path as fn(String) -> Source),
        ("query", Source::Query),
        ("body", Source::Body),
    ]
    .into_iter()
    .filter_map(|(k, f)| value[k].as_str().map(|v| f(v.to_owned())))
    .collect();
    match <[Source; 1]>::try_from(sources) {
        Ok([from]) => Ok(ResourceSpec { kind, from }),
        Err(_) => Err("x-resource needs exactly one of path, query or body".into()),
    }
}

/// Every operation in the spec. Fails on a missing `operationId` or `x-roles`, a
/// role nobody can hold, or an org or project role without an `x-resource` it
/// applies to: deny by default is enforced here, at build time.
pub fn operations(spec: &OpenApi) -> anyhow::Result<Vec<Operation>> {
    let value = serde_json::to_value(spec)?;
    let mut ops = Vec::new();
    let mut problems = Vec::new();
    for (path, item) in value["paths"].as_object().into_iter().flatten() {
        // Path-level extensions (`x-websocket`) aren't operations.
        for (method, op) in item
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(k, _)| !k.starts_with("x-"))
        {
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
            let resource = match op.get("x-resource") {
                None => None,
                Some(v) => match parse_resource(v) {
                    Ok(r) => Some(r),
                    Err(e) => {
                        problems.push(format!("{name}: {e}"));
                        None
                    }
                },
            };
            if let Some(ResourceSpec {
                from: Source::Path(param),
                ..
            }) = &resource
                && !path.contains(&format!("{{{param}}}"))
            {
                problems.push(format!(
                    "{name}: x-resource names no path parameter {param:?}"
                ));
            }
            for role in &roles {
                let known = role == PUBLIC
                    || role == AUTHENTICATED
                    || ROLES.iter().any(|(r, _)| r == role)
                    || scoped(role);
                if !known {
                    problems.push(format!("{name}: unknown role {role:?}"));
                } else if role == THREAD && resource.is_some() && !roles.iter().any(|r| scoped(r)) {
                    problems.push(format!(
                        "{name}: thread on a resource needs the project role threads act with"
                    ));
                } else if scoped(role) {
                    match &resource {
                        None => problems.push(format!("{name}: {role} needs an x-resource")),
                        Some(r) if role.starts_with("project:") && !r.kind.in_project() => {
                            problems.push(format!("{name}: {role} can't apply to a {}", r.kind))
                        }
                        Some(_) => {}
                    }
                }
            }
            ops.push(Operation {
                id: id.to_owned(),
                method: Method::from_str(&method.to_uppercase())?,
                path: path.clone(),
                roles,
                resource,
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
        let threads = op.roles.iter().any(|r| r == THREAD);
        let mut permit = |id: String, principal: &str, when: String| {
            out += &format!(
                "\n@id({id:?})\npermit ({principal}, action == Action::{:?}, resource){when};\n",
                op.id
            );
        };
        for role in &op.roles {
            let id = format!("{}:{role}", op.id);
            match role.as_str() {
                PUBLIC => permit(id, "principal", String::new()),
                AUTHENTICATED => permit(
                    id,
                    "principal",
                    "\nwhen { principal is User || principal is ServiceAccount }".to_owned(),
                ),
                THREAD if op.resource.is_some() => {}
                role if scoped(role) => {
                    let a = attr(role);
                    permit(
                        id,
                        "principal",
                        format!(
                            "\nwhen {{ (principal is User || principal is ServiceAccount) && resource has {a} && principal in resource.{a} }}"
                        ),
                    );
                    if threads {
                        permit(
                            format!("{}:thread:{role}", op.id),
                            "principal is Thread",
                            format!("\nwhen {{ resource has {a} && principal in resource.{a} }}"),
                        );
                    }
                }
                role => permit(id, &format!("principal in Role::{role:?}"), String::new()),
            }
        }
    }
    out
}

/// The generated policies followed by hand-written `rules`, as committed.
pub fn policies_with_rules(ops: &[Operation], source: &str, rules: &str) -> String {
    let mut out = policies(ops, source);
    if !rules.is_empty() {
        out += "\n// Hand-written rules (crates/api/src/auth/cluster.rules.cedar).\n\n";
        out += rules;
    }
    out
}

pub fn schema(ops: &[Operation], source: &str) -> String {
    let groups = |prefix: &str| -> String {
        SCOPED_ROLES
            .iter()
            .filter(|(r, _)| r.starts_with(prefix))
            .map(|(r, _)| format!("  {}?: Group,\n", attr(r)))
            .collect()
    };
    let (org, project) = (groups("org:"), groups("project:"));
    let mut by_type: Vec<(&str, Vec<String>)> = Vec::new();
    for op in ops {
        let ty = op.entity_type();
        let id = format!("{:?}", op.id);
        match by_type.iter_mut().find(|(t, _)| *t == ty) {
            Some((_, ids)) => ids.push(id),
            None => by_type.push((ty, vec![id])),
        }
    }
    by_type.sort();
    let actions: String = by_type
        .into_iter()
        .map(|(ty, ids)| {
            format!(
                "
action {} appliesTo {{
  principal: [User, ServiceAccount, Node, Operator, Runner, Thread, Agents, Anonymous],
  resource: [{ty}],
  context: AuthContext,
}};
",
                ids.join(",\n  ")
            )
        })
        .collect();
    format!(
        "{}
    entity Role in [Role];
    entity Group in [Group];
    entity User in [Role, Group];
    entity Node in [Role];
    entity Operator in [Role];
    entity Runner in [Role];
    entity Agents in [Role];
    entity Anonymous;
    entity Cluster;
    entity Org {{
    {org}}};
    entity Project in [Org] {{
    {org}{project}}};
    entity ServiceAccount in [Role, Group] {{
    {org}{project}}};
    entity Machine in [Project] {{
    {org}{project}}};
    entity Thread in [Project, Role, Group] {{
    {org}{project}}};
    type AuthContext = {{
      auth_method: String,
      auth_age_seconds: Long,
      step_up_seconds: Long,
    }};
    {actions}",
        header(source),
    )
}

pub struct Policies {
    set: PolicySet,
    schema: Schema,
    roles: Vec<Entity>,
    routes: HashMap<(Method, String), String>,
    ops: HashMap<String, Operation>,
    authorizer: Authorizer,
}

/// A resolved resource and what the principal holds there, for a decision.
#[derive(Clone, Copy)]
pub struct Scope<'a> {
    pub resource: &'a Resource,
    pub access: &'a Access,
}

/// How the caller last proved who they are, and how recent that must be for
/// sensitive actions (§18.2): the decision's context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Freshness {
    /// `device_key` (a device proves itself on every request), a web
    /// session's `device_code`, `passkey` or `oidc`, or another credential.
    pub method: String,
    /// Since that proof.
    pub age: std::time::Duration,
    /// `[auth] step_up`.
    pub step_up: std::time::Duration,
}

impl Freshness {
    /// Proved on this request, the way a device key is.
    pub fn now(method: &str) -> Self {
        Self {
            method: method.into(),
            age: std::time::Duration::ZERO,
            step_up: std::time::Duration::from_secs(300),
        }
    }

    fn context(&self) -> anyhow::Result<Context> {
        let secs = |d: std::time::Duration| i64::try_from(d.as_secs()).unwrap_or(i64::MAX);
        Ok(Context::from_pairs([
            (
                "auth_method".to_owned(),
                RestrictedExpression::new_string(self.method.clone()),
            ),
            (
                "auth_age_seconds".to_owned(),
                RestrictedExpression::new_long(secs(self.age)),
            ),
            (
                "step_up_seconds".to_owned(),
                RestrictedExpression::new_long(secs(self.step_up)),
            ),
        ])?)
    }
}

/// What a decision came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    Deny,
    /// Denied, but allowed after a fresh strong sign-in.
    StepUp,
}

impl Policies {
    pub fn from_spec(spec: &OpenApi) -> anyhow::Result<Self> {
        Self::from_spec_with_rules(spec, "")
    }

    /// The spec's generated policies plus hand-written `rules` (Cedar), all
    /// validated against the generated schema.
    pub fn from_spec_with_rules(spec: &OpenApi, rules: &str) -> anyhow::Result<Self> {
        let ops = operations(spec)?;
        let (schema, _) =
            Schema::from_cedarschema_str(&schema(&ops, "")).context("cedar schema")?;
        let set =
            PolicySet::from_str(&policies_with_rules(&ops, "", rules)).context("cedar policies")?;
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
            .iter()
            .map(|op| ((op.method.clone(), op.path.clone()), op.id.clone()))
            .collect();
        let ops = ops.into_iter().map(|op| (op.id.clone(), op)).collect();
        Ok(Self {
            set,
            schema,
            roles,
            routes,
            ops,
            authorizer: Authorizer::new(),
        })
    }

    /// The operation served at a route template (`/v1/devices/{id}`).
    pub fn operation(&self, method: &Method, path: &str) -> Option<&str> {
        self.routes
            .get(&(method.clone(), path.to_owned()))
            .map(String::as_str)
    }

    pub fn get(&self, operation: &str) -> Option<&Operation> {
        self.ops.get(operation)
    }

    /// Decide an operation that acts on the cluster.
    pub fn allows(&self, principal: &Principal, operation: &str) -> bool {
        self.decide(principal, operation, None)
    }

    /// Decide `operation` for `principal`, on the cluster or, with `scope`, on
    /// a resolved resource. Operations that name a resource are denied
    /// without one.
    pub fn decide(&self, principal: &Principal, operation: &str, scope: Option<Scope>) -> bool {
        self.verdict(principal, operation, scope, &Freshness::now("device_key")) == Verdict::Allow
    }

    /// Decide with how the caller signed in: a denial that a fresh strong
    /// sign-in would turn around is [`Verdict::StepUp`].
    pub fn verdict(
        &self,
        principal: &Principal,
        operation: &str,
        scope: Option<Scope>,
        auth: &Freshness,
    ) -> Verdict {
        let decide = |auth: &Freshness| match self.try_decide(principal, operation, scope, auth) {
            Ok(allowed) => allowed,
            Err(e) => {
                tracing::error!(error = %e, operation, "cedar decision");
                false
            }
        };
        if decide(auth) {
            return Verdict::Allow;
        }
        let strong = Freshness {
            step_up: auth.step_up,
            ..Freshness::now("passkey")
        };
        if *auth != strong && decide(&strong) {
            Verdict::StepUp
        } else {
            Verdict::Deny
        }
    }

    fn try_decide(
        &self,
        principal: &Principal,
        operation: &str,
        scope: Option<Scope>,
        auth: &Freshness,
    ) -> anyhow::Result<bool> {
        let Some(op) = self.ops.get(operation) else {
            return Ok(false);
        };
        let mut parents = HashSet::new();
        let who = match principal {
            // Admitted only to public operations, which the gate narrows further.
            Principal::Anonymous | Principal::Enrollment { .. } => uid("Anonymous", "anonymous"),
            Principal::User {
                id, cluster_role, ..
            } => {
                parents.extend(cluster_role.iter().map(|r| uid("Role", r)));
                uid("User", &id.to_string())
            }
            Principal::ServiceAccount { id, .. } => uid("ServiceAccount", &id.to_string()),
            Principal::Node { name } => {
                parents.insert(uid("Role", "node"));
                uid("Node", name)
            }
            Principal::Operator { key } => {
                parents.insert(uid("Role", "cluster:admin"));
                uid("Operator", key)
            }
            Principal::Runner { endpoint } => {
                parents.insert(uid("Role", "runner"));
                uid("Runner", endpoint)
            }
            Principal::Thread { id, .. } => {
                parents.insert(uid("Role", "thread"));
                uid("Thread", &id.to_string())
            }
            Principal::Agents => {
                parents.insert(uid("Role", "agents"));
                uid("Agents", "agents")
            }
        };

        let mut entities: HashMap<
            EntityUid,
            (HashMap<String, RestrictedExpression>, HashSet<EntityUid>),
        > = HashMap::new();
        let resource = match (&op.resource, scope) {
            (None, _) => uid("Cluster", "cluster"),
            (Some(spec), Some(Scope { resource, access })) if spec.kind == resource.kind => {
                let groups = Groups::new(resource);
                for (group, group_parents) in groups.hierarchy() {
                    entities.entry(group).or_default().1.extend(group_parents);
                }
                // Threads are in their acting-as user's project groups
                // (`access` holds those); nothing else is a member.
                if matches!(
                    principal,
                    Principal::User { .. }
                        | Principal::ServiceAccount { .. }
                        | Principal::Thread { .. }
                ) {
                    parents.extend(groups.held(access));
                }
                let res = uid(resource.kind.entity_type(), &resource.id.to_string());
                let entry = entities.entry(res.clone()).or_default();
                entry.0.extend(groups.attrs());
                match resource.kind {
                    Kind::Org | Kind::ServiceAccount => {}
                    Kind::Project => {
                        entry.1.insert(uid("Org", &resource.org.to_string()));
                    }
                    Kind::Machine | Kind::Thread => {
                        if let Some(p) = resource.project {
                            entry.1.insert(uid("Project", &p.to_string()));
                        }
                    }
                }
                res
            }
            (Some(_), _) => return Ok(false),
        };
        if !matches!(principal, Principal::Anonymous) || !parents.is_empty() {
            entities.entry(who.clone()).or_default().1.extend(parents);
        }

        let built = entities
            .into_iter()
            .map(|(uid, (attrs, parents))| Entity::new(uid, attrs, parents).map_err(Box::new))
            .collect::<Result<Vec<_>, _>>()?;
        let entities =
            Entities::from_entities(self.roles.iter().cloned().chain(built), Some(&self.schema))?;
        let request = Request::new(
            who,
            uid("Action", operation),
            resource,
            auth.context()?,
            Some(&self.schema),
        )?;
        Ok(self
            .authorizer
            .is_authorized(&request, &self.set, &entities)
            .decision()
            == Decision::Allow)
    }
}

/// The role groups of a resource's org and project.
struct Groups<'a> {
    resource: &'a Resource,
}

impl<'a> Groups<'a> {
    fn new(resource: &'a Resource) -> Self {
        Self { resource }
    }

    /// `Group::"org:<id>:admin"` for `org:admin`; `None` for a project role
    /// when the resource has no project.
    fn group(&self, role: &str) -> Option<EntityUid> {
        let (scope, name) = role.split_once(':')?;
        let id = match scope {
            "org" => self.resource.org,
            "project" => self.resource.project?,
            _ => return None,
        };
        Some(uid("Group", &format!("{scope}:{id}:{name}")))
    }

    fn hierarchy(&self) -> Vec<(EntityUid, HashSet<EntityUid>)> {
        SCOPED_ROLES
            .iter()
            .filter_map(|(role, implies)| {
                let group = self.group(role)?;
                let mut parents: HashSet<EntityUid> =
                    implies.iter().filter_map(|r| self.group(r)).collect();
                if *role == ORG_ROLE_OWNING_PROJECTS {
                    parents.extend(self.group("project:owner"));
                }
                Some((group, parents))
            })
            .collect()
    }

    fn attrs(&self) -> Vec<(String, RestrictedExpression)> {
        SCOPED_ROLES
            .iter()
            .filter(|(role, _)| self.resource.kind.in_project() || role.starts_with("org:"))
            .filter_map(|(role, _)| {
                Some((
                    attr(role),
                    RestrictedExpression::new_entity_uid(self.group(role)?),
                ))
            })
            .collect()
    }

    /// The groups of the roles `access` holds directly; the hierarchy gives
    /// the rest.
    fn held(&self, access: &Access) -> Vec<EntityUid> {
        let org = access.org.as_ref().map(|r| format!("org:{r}"));
        let project = access.project.as_ref().map(|r| format!("project:{r}"));
        [org, project]
            .into_iter()
            .flatten()
            .filter(|r| scoped(r))
            .filter_map(|r| self.group(&r))
            .collect()
    }
}

fn uid(kind: &str, id: &str) -> EntityUid {
    EntityUid::from_type_name_and_id(
        EntityTypeName::from_str(kind).expect("valid entity type"),
        EntityId::new(id),
    )
}
