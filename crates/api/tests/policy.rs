//! Every operation × every kind of principal × every role it can hold at the
//! resource, against the meaning of `x-roles` (§16.3): `public` is anyone,
//! `authenticated` is any user or service account, and a role is granted by
//! holding it or a role that implies it, at the cluster or at the resource's
//! org or project. `thread` admits thread tokens: on a resource, holding one
//! of the operation's project roles (as their acting-as user, §18.6);
//! without one, any thread.

use std::sync::Arc;

use anastro_api::auth::policy::{
    AUTHENTICATED, CLUSTER_RULES, Operation, PUBLIC, Policies, ROLES, Scope, THREAD, operations,
};
use anastro_api::auth::resource::SCOPED_ROLES;
use anastro_api::auth::{Access, Kind, Principal, Resource};
use anastro_api::{cluster_openapi, maintenance_openapi, node_openapi};
use uuid::Uuid;

fn user(role: Option<&str>) -> Principal {
    Principal::User {
        id: Uuid::now_v7(),
        name: "u".into(),
        cluster_role: role.map(Into::into),
        device: "d".into(),
        token: None,
    }
}

fn service_account() -> Principal {
    Principal::ServiceAccount {
        id: Uuid::now_v7(),
        name: "ci".into(),
        org: Uuid::now_v7(),
        project: None,
        role: "member".into(),
        token: None,
        service_token: None,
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
    ]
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

/// What an operator key may do on the cluster API: drain nodes for a rollout
/// and rebalance the hosts after it (§9.6).
const OPERATOR_KEY_OPERATIONS: &[&str] = &[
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
    // The hand-written rule: a service account mints no tokens.
    if matches!(principal, Principal::ServiceAccount { .. })
        && [
            "create_service_account_token",
            "create_service_account_api_token",
        ]
        .contains(&op.id.as_str())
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
    }
}

#[test]
fn every_role_on_every_operation() {
    for (spec, rules) in [
        (cluster_openapi(), CLUSTER_RULES),
        (node_openapi(), ""),
        (maintenance_openapi(), ""),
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

/// Sensitive actions need a recent strong sign-in; new credentials a recent
/// one of any kind (§18.2). Devices prove themselves on every request.
#[test]
fn human_storage_actions_reject_api_tokens_and_shredding_requires_step_up() {
    use anastro_api::auth::policy::{Freshness, Verdict};
    use std::time::Duration;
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
    let auth = |method: &str, age: u64| Freshness {
        method: method.into(),
        age: Duration::from_secs(age),
        step_up: Duration::from_secs(300),
    };
    for operation in [
        "pin_snapshot",
        "unpin_snapshot",
        "list_snapshot_pins",
        "mount_snapshot",
        "takeover_mount",
        "release_workstation_mount",
    ] {
        assert_eq!(
            policies.verdict(&alice, operation, Some(scope), &auth("device_key", 0)),
            Verdict::Allow,
            "{operation}"
        );
        assert_ne!(
            policies.verdict(&alice, operation, Some(scope), &auth("api_token", 0)),
            Verdict::Allow,
            "{operation}"
        );
    }
    let org = resource(Kind::Org, false);
    let scope = Scope {
        resource: &org,
        access: &owner,
    };
    for (method, age, expected) in [
        ("device_key", 0, Verdict::Allow),
        ("passkey", 299, Verdict::Allow),
        ("passkey", 300, Verdict::StepUp),
        ("device_code", 0, Verdict::StepUp),
    ] {
        assert_eq!(
            policies.verdict(&alice, "fs_org_shred", Some(scope), &auth(method, age)),
            expected
        );
    }
    assert_ne!(
        policies.verdict(&alice, "fs_org_shred", Some(scope), &auth("api_token", 0)),
        Verdict::Allow
    );
}

#[test]
fn sensitive_actions_need_fresh_auth() {
    use anastro_api::auth::policy::{Freshness, Verdict};
    use std::time::Duration;
    let policies = Policies::from_spec_with_rules(&cluster_openapi(), CLUSTER_RULES).unwrap();
    let alice = user(None);
    let auth = |method: &str, age: u64| Freshness {
        method: method.into(),
        age: Duration::from_secs(age),
        step_up: Duration::from_secs(300),
    };
    let decide = |op: &str, f: Freshness| policies.verdict(&alice, op, None, &f);
    for op in [
        "approve_device_login",
        "approve_web_login",
        "remove_passkey",
    ] {
        assert_eq!(decide(op, auth("device_key", 0)), Verdict::Allow, "{op}");
        assert_eq!(decide(op, auth("passkey", 299)), Verdict::Allow, "{op}");
        assert_eq!(decide(op, auth("oidc", 10)), Verdict::Allow, "{op}");
        assert_eq!(decide(op, auth("passkey", 300)), Verdict::StepUp, "{op}");
        assert_eq!(decide(op, auth("device_code", 0)), Verdict::StepUp, "{op}");
    }
    let admin = user(Some("cluster:admin"));
    for (method, age, expected) in [
        ("device_key", 0, Verdict::Allow),
        ("passkey", 299, Verdict::Allow),
        ("oidc", 10, Verdict::Allow),
        ("passkey", 300, Verdict::StepUp),
        ("device_code", 0, Verdict::StepUp),
    ] {
        assert_eq!(
            policies.verdict(&admin, "remove_github_app", None, &auth(method, age)),
            expected
        );
    }
    assert_eq!(
        decide("start_passkey_registration", auth("device_code", 10)),
        Verdict::Allow
    );
    assert_eq!(
        decide("start_passkey_registration", auth("device_code", 900)),
        Verdict::StepUp
    );
    // Everything else is as fresh as the session is.
    assert_eq!(
        decide("list_orgs", auth("device_code", 86400)),
        Verdict::Allow
    );
    // An API token, however new, makes no credentials and is no fresh sign-in;
    // nor is a device's tool call through `/mcp`.
    for method in ["api_token", "mcp"] {
        for op in [
            "create_api_token",
            "start_passkey_registration",
            "start_oidc_link",
        ] {
            assert_ne!(decide(op, auth(method, 0)), Verdict::Allow, "{method} {op}");
        }
        assert_eq!(
            decide("approve_device_login", auth(method, 0)),
            Verdict::StepUp,
            "{method}"
        );
        assert_eq!(decide("list_orgs", auth(method, 0)), Verdict::Allow);
    }
    // A denial no sign-in would turn around isn't a step-up.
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
    assert_eq!(
        policies.verdict(
            &alice,
            "delete_project",
            Some(scope),
            &auth("device_code", 0)
        ),
        Verdict::Deny
    );
    let owner = Access {
        project: Some("owner".into()),
        ..viewer.clone()
    };
    let scope = Scope {
        resource: &mine,
        access: &owner,
    };
    assert_eq!(
        policies.verdict(
            &alice,
            "delete_project",
            Some(scope),
            &auth("device_code", 0)
        ),
        Verdict::StepUp
    );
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
