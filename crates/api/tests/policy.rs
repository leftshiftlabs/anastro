//! Every operation × every kind of principal × every role it can hold at the
//! resource, against the meaning of `x-roles` (§16.3): `public` is anyone,
//! `authenticated` is any user or service account, and a role is granted by
//! holding it or a role that implies it, at the cluster or at the resource's
//! org or project. `thread` admits thread tokens: on a resource, holding one
//! of the operation's project roles (as their acting-as user, §18.6);
//! without one, any thread. `agent` admits registered host agents alone,
//! and they hold nothing else.

use std::sync::Arc;

use anastro_api::auth::policy::{
    AUTHENTICATED, CLUSTER_RULES, Operation, PUBLIC, Policies, ROLES, Scope, THREAD, operations,
};
use anastro_api::auth::resource::SCOPED_ROLES;
use anastro_api::auth::{Access, Kind, Principal, Resource};
use anastro_api::{
    agent_openapi, cluster_openapi, dwfs_openapi, maintenance_openapi, node_openapi,
};
use uuid::Uuid;

fn user(role: Option<&str>) -> Principal {
    Principal::User {
        id: Uuid::now_v7(),
        name: "u".into(),
        cluster_role: role.map(Into::into),
        device: "d".into(),
        key: None,
    }
}

fn service_account() -> Principal {
    Principal::ServiceAccount {
        id: Uuid::now_v7(),
        name: "ci".into(),
        org: Uuid::now_v7(),
        project: None,
        role: "member".into(),
        key: None,
    }
}

fn principals() -> Vec<(Principal, Vec<&'static str>)> {
    vec![
        (Principal::Anonymous, vec![]),
        (Principal::Node { name: "cp1".into() }, vec!["node"]),
        (
            Principal::Operator { key: "k".into() },
            vec!["cluster:admin"],
        ),
        (user(None), vec![]),
        (user(Some("cluster:viewer")), vec!["cluster:viewer"]),
        (user(Some("cluster:operator")), vec!["cluster:operator"]),
        (user(Some("cluster:admin")), vec!["cluster:admin"]),
        (service_account(), vec![]),
        (thread(), vec!["thread"]),
        (
            Principal::Runner {
                endpoint: "e".into(),
            },
            vec!["runner"],
        ),
        (host(), vec!["agent"]),
    ]
}

fn host() -> Principal {
    Principal::Host {
        id: Uuid::now_v7(),
        node: "w1".into(),
    }
}

fn thread() -> Principal {
    Principal::Thread {
        id: Uuid::now_v7(),
        project: Uuid::now_v7(),
        acting_as: Uuid::now_v7(),
        token_hash: Arc::new(Vec::new()),
    }
}

/// What a principal can hold at a resource: nothing, one role, or an org role
/// with a project role.
fn accesses(in_project: bool) -> Vec<Access> {
    let mut out = vec![Access {
        in_project,
        ..Access::default()
    }];
    let orgs = ["owner", "admin", "member", "viewer"];
    let projects: &[&str] = if in_project {
        &["owner", "editor", "viewer"]
    } else {
        &[]
    };
    for o in orgs {
        out.push(Access {
            org: Some(o.into()),
            project: None,
            in_project,
        });
        for p in projects {
            out.push(Access {
                org: Some(o.into()),
                project: Some((*p).into()),
                in_project,
            });
        }
    }
    for p in projects {
        out.push(Access {
            org: None,
            project: Some((*p).into()),
            in_project,
        });
    }
    out
}

/// The cluster roles `held` grants, following implications.
fn closure(held: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = held.iter().map(|r| r.to_string()).collect();
    let mut i = 0;
    while i < out.len() {
        if let Some((_, Some(next))) = ROLES.iter().find(|(r, _)| *r == out[i]) {
            out.push(next.to_string());
        }
        i += 1;
    }
    out
}

fn scoped(role: &str) -> bool {
    SCOPED_ROLES.iter().any(|(r, _)| *r == role)
}

/// What an operator key may do on the cluster API: check its health, drain
/// nodes for a rollout and rebalance the hosts after it (§9.6).
const OPERATOR_KEY_OPERATIONS: &[&str] = &[
    "health",
    "list_nodes",
    "list_hosts",
    "get_host",
    "cordon_host",
    "uncordon_host",
    "drain_host",
    "rebalance_hosts",
    "get_rebalance",
];

fn expected(
    op: &Operation,
    principal: &Principal,
    held: &[&str],
    access: &Access,
    cluster: bool,
) -> bool {
    if cluster
        && matches!(principal, Principal::Operator { .. })
        && !OPERATOR_KEY_OPERATIONS.contains(&op.id.as_str())
    {
        return false;
    }
    // The hand-written rule: a service account makes itself no keys.
    if matches!(principal, Principal::ServiceAccount { .. })
        && ["create_service_account_api_key"].contains(&op.id.as_str())
    {
        return false;
    }
    let roles = closure(held);
    let threads = op.roles.iter().any(|r| r == THREAD);
    op.roles.iter().any(|r| match r.as_str() {
        PUBLIC => true,
        AUTHENTICATED => matches!(
            principal,
            Principal::User { .. } | Principal::ServiceAccount { .. }
        ),
        r if scoped(r) => match principal {
            Principal::User { .. } | Principal::ServiceAccount { .. } => access.has(r),
            Principal::Thread { .. } => threads && access.has(r),
            _ => false,
        },
        THREAD if op.resource.is_some() => false,
        r => roles.iter().any(|h| h == r),
    })
}

fn resource(kind: Kind, in_project: bool) -> Resource {
    let org = Uuid::now_v7();
    Resource {
        kind,
        id: if kind == Kind::Org {
            org
        } else {
            Uuid::now_v7()
        },
        org,
        project: (in_project && kind.in_project()).then(Uuid::now_v7),
        assistant_of: None,
    }
}

#[test]
fn every_role_on_every_operation() {
    for (spec, rules) in [
        (cluster_openapi(), CLUSTER_RULES),
        (node_openapi(), ""),
        (maintenance_openapi(), ""),
        (dwfs_openapi(), ""),
        (agent_openapi(), ""),
    ] {
        check_spec(&spec, rules);
    }
}

fn check_spec(spec: &utoipa::openapi::OpenApi, rules: &str) {
    let policies = Policies::from_spec_with_rules(spec, rules).unwrap();
    let cluster = rules == CLUSTER_RULES;
    let ops = operations(spec).unwrap();
    assert!(!ops.is_empty());
    for op in &ops {
        assert_eq!(
            policies.operation(&op.method, &op.path),
            Some(op.id.as_str())
        );
        for (principal, held) in principals() {
            let Some(spec) = &op.resource else {
                assert_eq!(
                    policies.allows(&principal, &op.id),
                    expected(op, &principal, &held, &Access::default(), cluster),
                    "{} as {principal:?}",
                    op.id
                );
                continue;
            };
            assert!(
                !policies.allows(&principal, &op.id),
                "{} needs its resource",
                op.id
            );
            // Service accounts belong to an org or a project.
            let shapes: &[bool] = if spec.kind == Kind::ServiceAccount {
                &[false, true]
            } else {
                &[true]
            };
            for &in_project in shapes {
                let resource = resource(spec.kind, in_project);
                for access in accesses(resource.project.is_some()) {
                    let scope = Scope {
                        resource: &resource,
                        access: &access,
                    };
                    assert_eq!(
                        policies.decide(&principal, &op.id, Some(scope)),
                        expected(op, &principal, &held, &access, cluster),
                        "{} as {principal:?} holding {access:?} on {resource:?}",
                        op.id
                    );
                }
            }
        }
    }
}

#[test]
fn unknown_operations_are_denied() {
    let policies = Policies::from_spec(&cluster_openapi()).unwrap();
    for (principal, _) in principals() {
        assert!(!policies.allows(&principal, "no_such_operation"));
    }
}

/// A host agent registers as anyone does and then takes the `agent` role on
/// `anastro/agent/1`, and nothing elsewhere but what anyone may (§18.2).
#[test]
fn host_agents_hold_only_the_agent_role() {
    let agent = agent_openapi();
    let policies = Policies::from_spec(&agent).unwrap();
    for op in operations(&agent).unwrap() {
        let public = op.roles.iter().any(|r| r == PUBLIC);
        assert!(policies.allows(&host(), &op.id), "{}", op.id);
        assert_eq!(
            policies.allows(&Principal::Anonymous, &op.id),
            public,
            "{}",
            op.id
        );
        assert_eq!(
            policies.allows(&user(Some("cluster:admin")), &op.id),
            public,
            "{}",
            op.id
        );
    }
    for (spec, rules) in [
        (cluster_openapi(), CLUSTER_RULES),
        (node_openapi(), ""),
        (dwfs_openapi(), ""),
    ] {
        let policies = Policies::from_spec_with_rules(&spec, rules).unwrap();
        for op in operations(&spec).unwrap() {
            let public = op.roles.iter().any(|r| r == PUBLIC);
            assert_eq!(
                policies.allows(&host(), &op.id),
                public && op.resource.is_none(),
                "{}",
                op.id
            );
        }
    }
}

#[test]
fn node_role_does_not_grant_cluster_roles() {
    let policies = Policies::from_spec(&cluster_openapi()).unwrap();
    assert!(!policies.allows(&Principal::Node { name: "cp1".into() }, "list_nodes"));
}

/// A role at one resource says nothing about another of the same kind.
#[test]
fn roles_stay_with_their_resource() {
    let policies = Policies::from_spec(&cluster_openapi()).unwrap();
    let mine = resource(Kind::Project, true);
    let owner = Access {
        org: None,
        project: Some("owner".into()),
        in_project: true,
    };
    let alice = user(None);
    let scope = |resource| Scope {
        resource,
        access: &owner,
    };
    assert!(policies.decide(&alice, "delete_project", Some(scope(&mine))));
    // Cluster admins get nothing inside an org without membership (§18.8).
    let none = Access {
        in_project: true,
        ..Access::default()
    };
    let admin = user(Some("cluster:admin"));
    assert!(!policies.decide(
        &admin,
        "get_project",
        Some(Scope {
            resource: &mine,
            access: &none
        })
    ));
}

/// Workstation storage needs a person's device, not an API key (§13.15).
#[test]
fn human_storage_actions_reject_api_keys() {
    let policies = Policies::from_spec_with_rules(&cluster_openapi(), CLUSTER_RULES).unwrap();
    let alice = user(None);
    let machine = resource(Kind::Machine, true);
    let owner = Access {
        org: Some("owner".into()),
        project: None,
        in_project: true,
    };
    let scope = Scope {
        resource: &machine,
        access: &owner,
    };
    for operation in [
        "pin_snapshot",
        "unpin_snapshot",
        "list_snapshot_pins",
        "mount_snapshot",
        "takeover_mount",
        "release_workstation_mount",
    ] {
        assert!(
            policies.decide_as(&alice, operation, Some(scope), "device_key"),
            "{operation}"
        );
        assert!(
            !policies.decide_as(&alice, operation, Some(scope), "api_key"),
            "{operation}"
        );
    }
}

/// Sensitive actions need a person's device key (§18.2): not an API key,
/// and not a model's tool call through `/mcp`.
#[test]
fn sensitive_actions_need_a_device() {
    let policies = Policies::from_spec_with_rules(&cluster_openapi(), CLUSTER_RULES).unwrap();
    let alice = user(None);
    let admin = user(Some("cluster:admin"));
    let owner = Access {
        org: Some("owner".into()),
        project: None,
        in_project: true,
    };
    let org = resource(Kind::Org, false);
    let org_scope = Scope {
        resource: &org,
        access: &owner,
    };
    for method in ["device_key", "api_key", "mcp", "pairing_key"] {
        let device = method == "device_key";
        assert_eq!(
            policies.decide_as(&alice, "enroll_device", None, method),
            device,
            "{method}"
        );
        assert_eq!(
            policies.decide_as(&admin, "remove_github_app", None, method),
            device,
            "{method}"
        );
        assert_eq!(
            policies.decide_as(&admin, "reveal_cluster_secret", None, method),
            device,
            "{method}"
        );
        for op in ["disable_user", "enable_user", "set_cluster_role"] {
            assert_eq!(
                policies.decide_as(&admin, op, None, method),
                device,
                "{method} {op}"
            );
        }
        assert!(
            policies.decide_as(&admin, "list_users", None, method),
            "{method}"
        );
        for op in ["fs_org_shred", "delete_org"] {
            assert_eq!(
                policies.decide_as(&alice, op, Some(org_scope), method),
                device,
                "{method} {op}"
            );
        }
        // Everything else takes whatever proved who's calling.
        assert!(
            policies.decide_as(&alice, "list_orgs", None, method),
            "{method}"
        );
    }
    // An API key makes no credentials, and nor does a tool call.
    for method in ["api_key", "mcp"] {
        for op in ["create_api_key", "replace_device"] {
            assert!(
                !policies.decide_as(&alice, op, None, method),
                "{method} {op}"
            );
        }
    }
    // A device can't do what its roles don't allow.
    let mine = resource(Kind::Project, true);
    let viewer = Access {
        org: None,
        project: Some("viewer".into()),
        in_project: true,
    };
    let scope = Scope {
        resource: &mine,
        access: &viewer,
    };
    assert!(!policies.decide_as(&alice, "delete_project", Some(scope), "device_key"));
    let project_owner = Access {
        project: Some("owner".into()),
        ..viewer.clone()
    };
    let scope = Scope {
        resource: &mine,
        access: &project_owner,
    };
    assert!(policies.decide_as(&alice, "delete_project", Some(scope), "device_key"));
}

fn spec(path: &str, extensions: serde_json::Value) -> utoipa::openapi::OpenApi {
    let mut op = serde_json::json!({ "operationId": "op", "responses": {} });
    op.as_object_mut()
        .unwrap()
        .extend(extensions.as_object().unwrap().clone());
    serde_json::from_value(serde_json::json!({
        "openapi": "3.1.0",
        "info": { "title": "t", "version": "1" },
        "paths": { path: { "post": op } },
    }))
    .unwrap()
}

/// Machines and threads resolve to their project, so the machines and threads
/// APIs declare `project:` roles on them the way projects' operations do.
#[test]
fn machines_take_their_projects_roles() {
    let spec = spec(
        "/v1/machines/{id}/bash",
        serde_json::json!({
            "x-roles": ["project:editor"],
            "x-resource": { "kind": "machine", "path": "id" },
        }),
    );
    let policies = Policies::from_spec(&spec).unwrap();
    let machine = resource(Kind::Machine, true);
    let decide = |org: Option<&str>, project: Option<&str>| {
        let access = Access {
            org: org.map(Into::into),
            project: project.map(Into::into),
            in_project: true,
        };
        let scope = Scope {
            resource: &machine,
            access: &access,
        };
        policies.decide(&user(None), "op", Some(scope))
    };
    assert!(decide(None, Some("editor")));
    assert!(decide(None, Some("owner")));
    assert!(decide(Some("admin"), None), "org admins own its projects");
    assert!(!decide(None, Some("viewer")));
    assert!(!decide(Some("member"), None));
}

/// A thread on a machine operation that lists `thread` is decided by its
/// acting-as user's project role; on one that doesn't, by nothing.
#[test]
fn threads_act_as_their_user_where_operations_admit_them() {
    let admitting = spec(
        "/v1/machines/{id}/bash",
        serde_json::json!({
            "x-roles": ["project:editor", "thread"],
            "x-resource": { "kind": "machine", "path": "id" },
        }),
    );
    let policies = Policies::from_spec(&admitting).unwrap();
    let machine = resource(Kind::Machine, true);
    let decide = |principal: &Principal, project: Option<&str>| {
        let access = Access {
            org: None,
            project: project.map(Into::into),
            in_project: true,
        };
        let scope = Scope {
            resource: &machine,
            access: &access,
        };
        policies.decide(principal, "op", Some(scope))
    };
    assert!(decide(&thread(), Some("editor")));
    assert!(decide(&thread(), Some("owner")));
    assert!(!decide(&thread(), Some("viewer")));
    assert!(!decide(&thread(), None), "another project's machine");
    assert!(decide(&user(None), Some("editor")));

    let people_only = spec_of("project:editor");
    let policies = Policies::from_spec(&people_only).unwrap();
    let access = Access {
        org: None,
        project: Some("owner".into()),
        in_project: true,
    };
    let scope = Scope {
        resource: &machine,
        access: &access,
    };
    assert!(!policies.decide(&thread(), "op", Some(scope)));

    let err = operations(&spec(
        "/v1/machines/{id}",
        serde_json::json!({
            "x-roles": ["authenticated", "thread"],
            "x-resource": { "kind": "machine", "path": "id" },
        }),
    ))
    .unwrap_err()
    .to_string();
    assert!(err.contains("thread on a resource needs"), "{err}");
}

fn spec_of(role: &str) -> utoipa::openapi::OpenApi {
    spec(
        "/v1/machines/{id}/bash",
        serde_json::json!({
            "x-roles": [role],
            "x-resource": { "kind": "machine", "path": "id" },
        }),
    )
}

#[test]
fn scoped_roles_need_a_resource_they_apply_to() {
    for (path, ext, problem) in [
        (
            "/v1/x",
            serde_json::json!({ "x-roles": ["org:admin"] }),
            "needs an x-resource",
        ),
        (
            "/v1/orgs/{org}",
            serde_json::json!({
                "x-roles": ["project:editor"],
                "x-resource": { "kind": "org", "path": "org" },
            }),
            "can't apply to a org",
        ),
        (
            "/v1/orgs/{org}",
            serde_json::json!({
                "x-roles": ["org:admin"],
                "x-resource": { "kind": "org", "path": "id" },
            }),
            "no path parameter",
        ),
        (
            "/v1/x",
            serde_json::json!({
                "x-roles": ["org:admin"],
                "x-resource": { "kind": "planet", "body": "id" },
            }),
            "unknown resource kind",
        ),
    ] {
        let err = operations(&spec(path, ext)).unwrap_err().to_string();
        assert!(err.contains(problem), "{err}");
    }
}

/// An assistant's threads are its person's alone (docs/assistant.md §6.9):
/// an org admin owns every project but not someone's assistant, and a
/// cluster admin and a service account reach none.
#[test]
fn an_assistant_is_its_persons_alone() {
    let policies = Policies::from_spec_with_rules(&cluster_openapi(), CLUSTER_RULES).unwrap();
    let person = user(None);
    let Principal::User { id: person_id, .. } = &person else {
        unreachable!()
    };
    let mut thread = resource(Kind::Thread, true);
    thread.assistant_of = Some(*person_id);
    let decide = |thread: &Resource, who: &Principal, org: Option<&str>, project: Option<&str>| {
        let access = Access {
            org: org.map(Into::into),
            project: project.map(Into::into),
            in_project: true,
        };
        policies.decide(
            who,
            "thread_entries",
            Some(Scope {
                resource: thread,
                access: &access,
            }),
        )
    };
    assert!(decide(&thread, &person, None, Some("owner")));
    assert!(
        !decide(&thread, &user(None), Some("admin"), None),
        "an org admin"
    );
    assert!(!decide(
        &thread,
        &user(Some("cluster:admin")),
        Some("owner"),
        None
    ));
    assert!(!decide(&thread, &service_account(), None, Some("owner")));
    // Any other thread is the project's as before.
    thread.assistant_of = None;
    assert!(decide(&thread, &user(None), Some("admin"), None));
}
