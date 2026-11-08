// Generated from the x-roles in api/openapi/cluster.json by `cargo xtask codegen`. Do not edit.

@id("approve_device_login:authenticated")
permit (principal, action == Action::"approve_device_login", resource)
when { principal is User || principal is ServiceAccount };

@id("cluster_audit:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"cluster_audit", resource);

@id("create_org:authenticated")
permit (principal, action == Action::"create_org", resource)
when { principal is User || principal is ServiceAccount };

@id("create_org_service_account:org:admin")
permit (principal, action == Action::"create_org_service_account", resource)
when { resource has org_admin && principal in resource.org_admin };

@id("create_project:org:member")
permit (principal, action == Action::"create_project", resource)
when { resource has org_member && principal in resource.org_member };

@id("create_project_service_account:project:owner")
permit (principal, action == Action::"create_project_service_account", resource)
when { resource has project_owner && principal in resource.project_owner };

@id("create_service_account_token:org:admin")
permit (principal, action == Action::"create_service_account_token", resource)
when { resource has org_admin && principal in resource.org_admin };

@id("create_service_account_token:project:owner")
permit (principal, action == Action::"create_service_account_token", resource)
when { resource has project_owner && principal in resource.project_owner };

@id("delete_org:org:owner")
permit (principal, action == Action::"delete_org", resource)
when { resource has org_owner && principal in resource.org_owner };

@id("delete_project:project:owner")
permit (principal, action == Action::"delete_project", resource)
when { resource has project_owner && principal in resource.project_owner };

@id("delete_service_account:org:admin")
permit (principal, action == Action::"delete_service_account", resource)
when { resource has org_admin && principal in resource.org_admin };

@id("delete_service_account:project:owner")
permit (principal, action == Action::"delete_service_account", resource)
when { resource has project_owner && principal in resource.project_owner };

@id("device_login_status:public")
permit (principal, action == Action::"device_login_status", resource);

@id("get_org:org:viewer")
permit (principal, action == Action::"get_org", resource)
when { resource has org_viewer && principal in resource.org_viewer };

@id("get_org:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"get_org", resource);

@id("get_project:project:viewer")
permit (principal, action == Action::"get_project", resource)
when { resource has project_viewer && principal in resource.project_viewer };

@id("get_service_account:org:admin")
permit (principal, action == Action::"get_service_account", resource)
when { resource has org_admin && principal in resource.org_admin };

@id("get_service_account:project:viewer")
permit (principal, action == Action::"get_service_account", resource)
when { resource has project_viewer && principal in resource.project_viewer };

@id("health:public")
permit (principal, action == Action::"health", resource);

@id("leave_org:org:viewer")
permit (principal, action == Action::"leave_org", resource)
when { resource has org_viewer && principal in resource.org_viewer };

@id("list_all_orgs:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"list_all_orgs", resource);

@id("list_devices:authenticated")
permit (principal, action == Action::"list_devices", resource)
when { principal is User || principal is ServiceAccount };

@id("list_nodes:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"list_nodes", resource);

@id("list_org_members:org:viewer")
permit (principal, action == Action::"list_org_members", resource)
when { resource has org_viewer && principal in resource.org_viewer };

@id("list_org_service_accounts:org:admin")
permit (principal, action == Action::"list_org_service_accounts", resource)
when { resource has org_admin && principal in resource.org_admin };

@id("list_orgs:authenticated")
permit (principal, action == Action::"list_orgs", resource)
when { principal is User || principal is ServiceAccount };

@id("list_project_members:project:viewer")
permit (principal, action == Action::"list_project_members", resource)
when { resource has project_viewer && principal in resource.project_viewer };

@id("list_project_service_accounts:project:viewer")
permit (principal, action == Action::"list_project_service_accounts", resource)
when { resource has project_viewer && principal in resource.project_viewer };

@id("list_projects:authenticated")
permit (principal, action == Action::"list_projects", resource)
when { principal is User || principal is ServiceAccount };

@id("org_audit:org:admin")
permit (principal, action == Action::"org_audit", resource)
when { resource has org_admin && principal in resource.org_admin };

@id("remove_org_member:org:admin")
permit (principal, action == Action::"remove_org_member", resource)
when { resource has org_admin && principal in resource.org_admin };

@id("remove_project_member:project:owner")
permit (principal, action == Action::"remove_project_member", resource)
when { resource has project_owner && principal in resource.project_owner };

@id("rename_org:org:owner")
permit (principal, action == Action::"rename_org", resource)
when { resource has org_owner && principal in resource.org_owner };

@id("rename_project:project:owner")
permit (principal, action == Action::"rename_project", resource)
when { resource has project_owner && principal in resource.project_owner };

@id("revoke_device:authenticated")
permit (principal, action == Action::"revoke_device", resource)
when { principal is User || principal is ServiceAccount };

@id("revoke_service_account_tokens:org:admin")
permit (principal, action == Action::"revoke_service_account_tokens", resource)
when { resource has org_admin && principal in resource.org_admin };

@id("revoke_service_account_tokens:project:owner")
permit (principal, action == Action::"revoke_service_account_tokens", resource)
when { resource has project_owner && principal in resource.project_owner };

@id("set_org_member:org:admin")
permit (principal, action == Action::"set_org_member", resource)
when { resource has org_admin && principal in resource.org_admin };

@id("set_project_member:project:owner")
permit (principal, action == Action::"set_project_member", resource)
when { resource has project_owner && principal in resource.project_owner };

@id("start_device_login:public")
permit (principal, action == Action::"start_device_login", resource);

@id("version:public")
permit (principal, action == Action::"version", resource);

@id("whoami:public")
permit (principal, action == Action::"whoami", resource);

// Hand-written rules (crates/api/src/auth/cluster.rules.cedar).

// A service account's tokens can't mint more of its tokens: every token is
// narrower than what it came from, and one that renewed itself would never
// expire (§18.4).
@id("service-accounts-mint-no-tokens")
forbid (
  principal is ServiceAccount,
  action == Action::"create_service_account_token",
  resource
);
