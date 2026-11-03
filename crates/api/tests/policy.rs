//! Every operation × every kind of principal, against the meaning of `x-roles`
//! (§16.3): `public` is anyone, `authenticated` is any user, and a role is
//! granted by holding it or a role that implies it.

use anastro_api::auth::Principal;
use anastro_api::auth::policy::{AUTHENTICATED, Operation, PUBLIC, Policies, ROLES, operations};
use anastro_api::{cluster_openapi, node_openapi};

fn principals() -> Vec<(Principal, Vec<&'static str>)> {
    let user = |role: Option<&str>| Principal::User {
        id: uuid::Uuid::now_v7(),
        name: "u".into(),
        cluster_role: role.map(Into::into),
        device: "d".into(),
    };
    vec![
        (Principal::Anonymous, vec![]),
        (Principal::Node { name: "cp1".into() }, vec!["node"]),
        (user(None), vec![]),
        (user(Some("cluster:viewer")), vec!["cluster:viewer"]),
        (user(Some("cluster:operator")), vec!["cluster:operator"]),
        (user(Some("cluster:admin")), vec!["cluster:admin"]),
    ]
}

/// The roles `held` grants, following implications.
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

fn expected(op: &Operation, principal: &Principal, held: &[&str]) -> bool {
    let roles = closure(held);
    op.roles.iter().any(|r| match r.as_str() {
        PUBLIC => true,
        AUTHENTICATED => matches!(principal, Principal::User { .. }),
        r => roles.iter().any(|h| h == r),
    })
}

#[test]
fn every_role_on_every_operation() {
    for spec in [cluster_openapi(), node_openapi()] {
        check_spec(&spec);
    }
}

fn check_spec(spec: &utoipa::openapi::OpenApi) {
    let policies = Policies::from_spec(spec).unwrap();
    let ops = operations(spec).unwrap();
    assert!(!ops.is_empty());
    for op in &ops {
        assert_eq!(
            policies.operation(&op.method, &op.path),
            Some(op.id.as_str())
        );
        for (principal, held) in principals() {
            assert_eq!(
                policies.allows(&principal, &op.id),
                expected(op, &principal, &held),
                "{} as {principal:?}",
                op.id
            );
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
