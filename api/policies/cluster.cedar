// Generated from the x-roles in api/openapi/cluster.json by `cargo xtask codegen`. Do not edit.

@id("abort_thread:authenticated")
permit (principal, action == Action::"abort_thread", resource)
when { principal is User || principal is ServiceAccount };

@id("approve_device_login:authenticated")
permit (principal, action == Action::"approve_device_login", resource)
when { principal is User || principal is ServiceAccount };

@id("approve_web_login:authenticated")
permit (principal, action == Action::"approve_web_login", resource)
when { principal is User || principal is ServiceAccount };

@id("archive_thread:authenticated")
permit (principal, action == Action::"archive_thread", resource)
when { principal is User || principal is ServiceAccount };

@id("attach_machine:authenticated")
permit (principal, action == Action::"attach_machine", resource)
when { principal is User || principal is ServiceAccount };

@id("bash:authenticated")
permit (principal, action == Action::"bash", resource)
when { principal is User || principal is ServiceAccount };

@id("cluster_audit:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"cluster_audit", resource);

@id("complete_web_login:public")
permit (principal, action == Action::"complete_web_login", resource);

@id("cordon_host:cluster:operator")
permit (principal in Role::"cluster:operator", action == Action::"cordon_host", resource);

@id("create_inference_token:authenticated")
permit (principal, action == Action::"create_inference_token", resource)
when { principal is User || principal is ServiceAccount };

@id("create_machine:authenticated")
permit (principal, action == Action::"create_machine", resource)
when { principal is User || principal is ServiceAccount };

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

@id("create_thread:authenticated")
permit (principal, action == Action::"create_thread", resource)
when { principal is User || principal is ServiceAccount };

@id("decide_approval:authenticated")
permit (principal, action == Action::"decide_approval", resource)
when { principal is User || principal is ServiceAccount };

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

@id("destroy_machine:authenticated")
permit (principal, action == Action::"destroy_machine", resource)
when { principal is User || principal is ServiceAccount };

@id("detach_machine:authenticated")
permit (principal, action == Action::"detach_machine", resource)
when { principal is User || principal is ServiceAccount };

@id("device_login_status:public")
permit (principal, action == Action::"device_login_status", resource);

@id("fork_thread:authenticated")
permit (principal, action == Action::"fork_thread", resource)
when { principal is User || principal is ServiceAccount };

@id("fs_reindex:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"fs_reindex", resource);

@id("fs_status:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"fs_status", resource);

@id("get_host:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"get_host", resource);

@id("get_inference_account:authenticated")
permit (principal, action == Action::"get_inference_account", resource)
when { principal is User || principal is ServiceAccount };

@id("get_inference_login:authenticated")
permit (principal, action == Action::"get_inference_login", resource)
when { principal is User || principal is ServiceAccount };

@id("get_machine:authenticated")
permit (principal, action == Action::"get_machine", resource)
when { principal is User || principal is ServiceAccount };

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

@id("get_thread:authenticated")
permit (principal, action == Action::"get_thread", resource)
when { principal is User || principal is ServiceAccount };

@id("health:public")
permit (principal, action == Action::"health", resource);

@id("inference_anthropic_messages:public")
permit (principal, action == Action::"inference_anthropic_messages", resource);

@id("inference_chat_completions:public")
permit (principal, action == Action::"inference_chat_completions", resource);

@id("inference_messages:public")
permit (principal, action == Action::"inference_messages", resource);

@id("inference_models:public")
permit (principal, action == Action::"inference_models", resource);

@id("inference_responses:public")
permit (principal, action == Action::"inference_responses", resource);

@id("inference_usage:public")
permit (principal, action == Action::"inference_usage", resource);

@id("leave_org:org:viewer")
permit (principal, action == Action::"leave_org", resource)
when { resource has org_viewer && principal in resource.org_viewer };

@id("link_inference_account:authenticated")
permit (principal, action == Action::"link_inference_account", resource)
when { principal is User || principal is ServiceAccount };

@id("list_all_orgs:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"list_all_orgs", resource);

@id("list_devices:authenticated")
permit (principal, action == Action::"list_devices", resource)
when { principal is User || principal is ServiceAccount };

@id("list_hosts:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"list_hosts", resource);

@id("list_inference_accounts:authenticated")
permit (principal, action == Action::"list_inference_accounts", resource)
when { principal is User || principal is ServiceAccount };

@id("list_inference_tokens:authenticated")
permit (principal, action == Action::"list_inference_tokens", resource)
when { principal is User || principal is ServiceAccount };

@id("list_machines:authenticated")
permit (principal, action == Action::"list_machines", resource)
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

@id("list_sessions:authenticated")
permit (principal, action == Action::"list_sessions", resource)
when { principal is User || principal is ServiceAccount };

@id("list_threads:authenticated")
permit (principal, action == Action::"list_threads", resource)
when { principal is User || principal is ServiceAccount };

@id("machine_terminal:authenticated")
permit (principal, action == Action::"machine_terminal", resource)
when { principal is User || principal is ServiceAccount };

@id("mint_thread_token:agents")
permit (principal in Role::"agents", action == Action::"mint_thread_token", resource);

@id("org_audit:org:admin")
permit (principal, action == Action::"org_audit", resource)
when { resource has org_admin && principal in resource.org_admin };

@id("reauth_inference_account:authenticated")
permit (principal, action == Action::"reauth_inference_account", resource)
when { principal is User || principal is ServiceAccount };

@id("remove_inference_account:authenticated")
permit (principal, action == Action::"remove_inference_account", resource)
when { principal is User || principal is ServiceAccount };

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

@id("resume_machine:authenticated")
permit (principal, action == Action::"resume_machine", resource)
when { principal is User || principal is ServiceAccount };

@id("retry_thread:authenticated")
permit (principal, action == Action::"retry_thread", resource)
when { principal is User || principal is ServiceAccount };

@id("revoke_device:authenticated")
permit (principal, action == Action::"revoke_device", resource)
when { principal is User || principal is ServiceAccount };

@id("revoke_inference_token:authenticated")
permit (principal, action == Action::"revoke_inference_token", resource)
when { principal is User || principal is ServiceAccount };

@id("revoke_service_account_tokens:org:admin")
permit (principal, action == Action::"revoke_service_account_tokens", resource)
when { resource has org_admin && principal in resource.org_admin };

@id("revoke_service_account_tokens:project:owner")
permit (principal, action == Action::"revoke_service_account_tokens", resource)
when { resource has project_owner && principal in resource.project_owner };

@id("revoke_session:authenticated")
permit (principal, action == Action::"revoke_session", resource)
when { principal is User || principal is ServiceAccount };

@id("rollback_thread:authenticated")
permit (principal, action == Action::"rollback_thread", resource)
when { principal is User || principal is ServiceAccount };

@id("send_message:authenticated")
permit (principal, action == Action::"send_message", resource)
when { principal is User || principal is ServiceAccount };

@id("set_default_inference_account:authenticated")
permit (principal, action == Action::"set_default_inference_account", resource)
when { principal is User || principal is ServiceAccount };

@id("set_org_member:org:admin")
permit (principal, action == Action::"set_org_member", resource)
when { resource has org_admin && principal in resource.org_admin };

@id("set_project_member:project:owner")
permit (principal, action == Action::"set_project_member", resource)
when { resource has project_owner && principal in resource.project_owner };

@id("sign_out:public")
permit (principal, action == Action::"sign_out", resource);

@id("signal_machine:authenticated")
permit (principal, action == Action::"signal_machine", resource)
when { principal is User || principal is ServiceAccount };

@id("spin_down_machine:authenticated")
permit (principal, action == Action::"spin_down_machine", resource)
when { principal is User || principal is ServiceAccount };

@id("start_device_login:public")
permit (principal, action == Action::"start_device_login", resource);

@id("start_web_login:public")
permit (principal, action == Action::"start_web_login", resource);

@id("steer_thread:authenticated")
permit (principal, action == Action::"steer_thread", resource)
when { principal is User || principal is ServiceAccount };

@id("take_over_thread:authenticated")
permit (principal, action == Action::"take_over_thread", resource)
when { principal is User || principal is ServiceAccount };

@id("test_inference_account:authenticated")
permit (principal, action == Action::"test_inference_account", resource)
when { principal is User || principal is ServiceAccount };

@id("thread_entries:authenticated")
permit (principal, action == Action::"thread_entries", resource)
when { principal is User || principal is ServiceAccount };

@id("thread_events:authenticated")
permit (principal, action == Action::"thread_events", resource)
when { principal is User || principal is ServiceAccount };

@id("uncordon_host:cluster:operator")
permit (principal in Role::"cluster:operator", action == Action::"uncordon_host", resource);

@id("update_inference_account:authenticated")
permit (principal, action == Action::"update_inference_account", resource)
when { principal is User || principal is ServiceAccount };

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
