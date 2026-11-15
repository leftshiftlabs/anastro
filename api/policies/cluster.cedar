// Generated from the x-roles in api/openapi/cluster.json by `cargo xtask codegen`. Do not edit.

@id("abort_thread:project:editor")
permit (principal, action == Action::"abort_thread", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("act_on_pull_request:project:editor")
permit (principal, action == Action::"act_on_pull_request", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("add_mcp_server:org:admin")
permit (principal, action == Action::"add_mcp_server", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_admin && principal in resource.org_admin };

@id("add_project_repo:project:owner")
permit (principal, action == Action::"add_project_repo", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_owner && principal in resource.project_owner };

@id("admit_host:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"admit_host", resource);

@id("answer_question:project:editor")
permit (principal, action == Action::"answer_question", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("approve_device_login:authenticated")
permit (principal, action == Action::"approve_device_login", resource)
when { principal is User || principal is ServiceAccount };

@id("approve_web_login:authenticated")
permit (principal, action == Action::"approve_web_login", resource)
when { principal is User || principal is ServiceAccount };

@id("archive_thread:project:editor")
permit (principal, action == Action::"archive_thread", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("attach_machine:project:editor")
permit (principal, action == Action::"attach_machine", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("attach_machine:thread:project:editor")
permit (principal is Thread, action == Action::"attach_machine", resource)
when { resource has project_editor && principal in resource.project_editor };

@id("auth_methods:public")
permit (principal, action == Action::"auth_methods", resource);

@id("authorize_mcp_client:public")
permit (principal, action == Action::"authorize_mcp_client", resource);

@id("bash:project:editor")
permit (principal, action == Action::"bash", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("bash:thread:project:editor")
permit (principal is Thread, action == Action::"bash", resource)
when { resource has project_editor && principal in resource.project_editor };

@id("benchmark_node:cluster:operator")
permit (principal in Role::"cluster:operator", action == Action::"benchmark_node", resource);

@id("bind_secret:project:owner")
permit (principal, action == Action::"bind_secret", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_owner && principal in resource.project_owner };

@id("browse_mcp_catalog:authenticated")
permit (principal, action == Action::"browse_mcp_catalog", resource)
when { principal is User || principal is ServiceAccount };

@id("call_thread_mcp_tool:project:editor")
permit (principal, action == Action::"call_thread_mcp_tool", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("call_thread_mcp_tool:thread:project:editor")
permit (principal is Thread, action == Action::"call_thread_mcp_tool", resource)
when { resource has project_editor && principal in resource.project_editor };

@id("cancel_subagent:project:editor")
permit (principal, action == Action::"cancel_subagent", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("cancel_subagent:thread:project:editor")
permit (principal is Thread, action == Action::"cancel_subagent", resource)
when { resource has project_editor && principal in resource.project_editor };

@id("checkpoint_machine:project:editor")
permit (principal, action == Action::"checkpoint_machine", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("checkpoint_machine:thread:project:editor")
permit (principal is Thread, action == Action::"checkpoint_machine", resource)
when { resource has project_editor && principal in resource.project_editor };

@id("claim_github_installations:org:admin")
permit (principal, action == Action::"claim_github_installations", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_admin && principal in resource.org_admin };

@id("clear_thread:project:editor")
permit (principal, action == Action::"clear_thread", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("cloudflare_access_sign_in:public")
permit (principal, action == Action::"cloudflare_access_sign_in", resource);

@id("cluster_audit:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"cluster_audit", resource);

@id("compact_thread:project:editor")
permit (principal, action == Action::"compact_thread", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("complete_web_login:public")
permit (principal, action == Action::"complete_web_login", resource);

@id("connect_mcp_server:authenticated")
permit (principal, action == Action::"connect_mcp_server", resource)
when { principal is User || principal is ServiceAccount };

@id("connect_onepassword:org:member")
permit (principal, action == Action::"connect_onepassword", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_member && principal in resource.org_member };

@id("convert_github_app_manifest:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"convert_github_app_manifest", resource);

@id("cordon_host:cluster:operator")
permit (principal in Role::"cluster:operator", action == Action::"cordon_host", resource);

@id("create_api_token:authenticated")
permit (principal, action == Action::"create_api_token", resource)
when { principal is User || principal is ServiceAccount };

@id("create_inference_token:authenticated")
permit (principal, action == Action::"create_inference_token", resource)
when { principal is User || principal is ServiceAccount };

@id("create_invite:org:admin")
permit (principal, action == Action::"create_invite", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_admin && principal in resource.org_admin };

@id("create_machine:project:editor")
permit (principal, action == Action::"create_machine", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("create_machine:thread:project:editor")
permit (principal is Thread, action == Action::"create_machine", resource)
when { resource has project_editor && principal in resource.project_editor };

@id("create_org:authenticated")
permit (principal, action == Action::"create_org", resource)
when { principal is User || principal is ServiceAccount };

@id("create_org_service_account:org:admin")
permit (principal, action == Action::"create_org_service_account", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_admin && principal in resource.org_admin };

@id("create_project:org:member")
permit (principal, action == Action::"create_project", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_member && principal in resource.org_member };

@id("create_project_service_account:project:owner")
permit (principal, action == Action::"create_project_service_account", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_owner && principal in resource.project_owner };

@id("create_pull_request_comment:project:editor")
permit (principal, action == Action::"create_pull_request_comment", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("create_pull_request_comment:thread:project:editor")
permit (principal is Thread, action == Action::"create_pull_request_comment", resource)
when { resource has project_editor && principal in resource.project_editor };

@id("create_recovery_link:authenticated")
permit (principal, action == Action::"create_recovery_link", resource)
when { principal is User || principal is ServiceAccount };

@id("create_service_account_api_token:org:admin")
permit (principal, action == Action::"create_service_account_api_token", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_admin && principal in resource.org_admin };

@id("create_service_account_api_token:project:owner")
permit (principal, action == Action::"create_service_account_api_token", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_owner && principal in resource.project_owner };

@id("create_service_account_token:org:admin")
permit (principal, action == Action::"create_service_account_token", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_admin && principal in resource.org_admin };

@id("create_service_account_token:project:owner")
permit (principal, action == Action::"create_service_account_token", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_owner && principal in resource.project_owner };

@id("create_thread:project:editor")
permit (principal, action == Action::"create_thread", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("decide_approval:project:editor")
permit (principal, action == Action::"decide_approval", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("decide_mcp_consent:authenticated")
permit (principal, action == Action::"decide_mcp_consent", resource)
when { principal is User || principal is ServiceAccount };

@id("decide_secret_approval:project:editor")
permit (principal, action == Action::"decide_secret_approval", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("decide_secret_save:project:editor")
permit (principal, action == Action::"decide_secret_save", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("delete_org:org:owner")
permit (principal, action == Action::"delete_org", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_owner && principal in resource.org_owner };

@id("delete_project:project:owner")
permit (principal, action == Action::"delete_project", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_owner && principal in resource.project_owner };

@id("delete_service_account:org:admin")
permit (principal, action == Action::"delete_service_account", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_admin && principal in resource.org_admin };

@id("delete_service_account:project:owner")
permit (principal, action == Action::"delete_service_account", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_owner && principal in resource.project_owner };

@id("delete_thread:project:editor")
permit (principal, action == Action::"delete_thread", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("destroy_machine:project:editor")
permit (principal, action == Action::"destroy_machine", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("destroy_machine:thread:project:editor")
permit (principal is Thread, action == Action::"destroy_machine", resource)
when { resource has project_editor && principal in resource.project_editor };

@id("detach_machine:project:editor")
permit (principal, action == Action::"detach_machine", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("detach_machine:thread:project:editor")
permit (principal is Thread, action == Action::"detach_machine", resource)
when { resource has project_editor && principal in resource.project_editor };

@id("device_login_status:public")
permit (principal, action == Action::"device_login_status", resource);

@id("disconnect_mcp_server:authenticated")
permit (principal, action == Action::"disconnect_mcp_server", resource)
when { principal is User || principal is ServiceAccount };

@id("disconnect_onepassword:org:member")
permit (principal, action == Action::"disconnect_onepassword", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_member && principal in resource.org_member };

@id("drain_host:cluster:operator")
permit (principal in Role::"cluster:operator", action == Action::"drain_host", resource);

@id("edit_queued:project:editor")
permit (principal, action == Action::"edit_queued", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("enroll_device:authenticated")
permit (principal, action == Action::"enroll_device", resource)
when { principal is User || principal is ServiceAccount };

@id("exchange_mcp_code:public")
permit (principal, action == Action::"exchange_mcp_code", resource);

@id("finish_enrollment:public")
permit (principal, action == Action::"finish_enrollment", resource);

@id("finish_oidc_sign_in:public")
permit (principal, action == Action::"finish_oidc_sign_in", resource);

@id("finish_passkey_reauth:authenticated")
permit (principal, action == Action::"finish_passkey_reauth", resource)
when { principal is User || principal is ServiceAccount };

@id("finish_passkey_registration:authenticated")
permit (principal, action == Action::"finish_passkey_registration", resource)
when { principal is User || principal is ServiceAccount };

@id("finish_passkey_sign_in:public")
permit (principal, action == Action::"finish_passkey_sign_in", resource);

@id("fork_thread:project:editor")
permit (principal, action == Action::"fork_thread", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("fs_gc:cluster:operator")
permit (principal in Role::"cluster:operator", action == Action::"fs_gc", resource);

@id("fs_org_shred:org:owner")
permit (principal, action == Action::"fs_org_shred", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_owner && principal in resource.org_owner };

@id("fs_reindex:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"fs_reindex", resource);

@id("fs_rekey:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"fs_rekey", resource);

@id("fs_status:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"fs_status", resource);

@id("get_enrollment:public")
permit (principal, action == Action::"get_enrollment", resource);

@id("get_git_settings:org:viewer")
permit (principal, action == Action::"get_git_settings", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_viewer && principal in resource.org_viewer };

@id("get_github_app:authenticated")
permit (principal, action == Action::"get_github_app", resource)
when { principal is User || principal is ServiceAccount };

@id("get_github_user:authenticated")
permit (principal, action == Action::"get_github_user", resource)
when { principal is User || principal is ServiceAccount };

@id("get_host:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"get_host", resource);

@id("get_inference_account:authenticated")
permit (principal, action == Action::"get_inference_account", resource)
when { principal is User || principal is ServiceAccount };

@id("get_inference_login:authenticated")
permit (principal, action == Action::"get_inference_login", resource)
when { principal is User || principal is ServiceAccount };

@id("get_machine:project:viewer")
permit (principal, action == Action::"get_machine", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("get_machine:thread:project:viewer")
permit (principal is Thread, action == Action::"get_machine", resource)
when { resource has project_viewer && principal in resource.project_viewer };

@id("get_machine_defaults:project:viewer")
permit (principal, action == Action::"get_machine_defaults", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("get_mcp_consent:authenticated")
permit (principal, action == Action::"get_mcp_consent", resource)
when { principal is User || principal is ServiceAccount };

@id("get_mcp_server:authenticated")
permit (principal, action == Action::"get_mcp_server", resource)
when { principal is User || principal is ServiceAccount };

@id("get_node_hardware:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"get_node_hardware", resource);

@id("get_op_item:org:member")
permit (principal, action == Action::"get_op_item", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_member && principal in resource.org_member };

@id("get_org:org:viewer")
permit (principal, action == Action::"get_org", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_viewer && principal in resource.org_viewer };

@id("get_org:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"get_org", resource);

@id("get_project:project:viewer")
permit (principal, action == Action::"get_project", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("get_project_inference:project:viewer")
permit (principal, action == Action::"get_project_inference", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("get_project_notes:project:viewer")
permit (principal, action == Action::"get_project_notes", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("get_project_notes:thread:project:viewer")
permit (principal is Thread, action == Action::"get_project_notes", resource)
when { resource has project_viewer && principal in resource.project_viewer };

@id("get_rebalance:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"get_rebalance", resource);

@id("get_service_account:org:admin")
permit (principal, action == Action::"get_service_account", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_admin && principal in resource.org_admin };

@id("get_service_account:project:viewer")
permit (principal, action == Action::"get_service_account", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("get_subagent:project:viewer")
permit (principal, action == Action::"get_subagent", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("get_subagent:thread:project:viewer")
permit (principal is Thread, action == Action::"get_subagent", resource)
when { resource has project_viewer && principal in resource.project_viewer };

@id("get_thread:project:viewer")
permit (principal, action == Action::"get_thread", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("get_thread_pull_request:project:viewer")
permit (principal, action == Action::"get_thread_pull_request", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("get_thread_pull_request:thread:project:viewer")
permit (principal is Thread, action == Action::"get_thread_pull_request", resource)
when { resource has project_viewer && principal in resource.project_viewer };

@id("github_setup:public")
permit (principal, action == Action::"github_setup", resource);

@id("github_webhook:public")
permit (principal, action == Action::"github_webhook", resource);

@id("health:public")
permit (principal, action == Action::"health", resource);

@id("import_github_app:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"import_github_app", resource);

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

@id("install_github_app:org:admin")
permit (principal, action == Action::"install_github_app", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_admin && principal in resource.org_admin };

@id("leave_org:org:viewer")
permit (principal, action == Action::"leave_org", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_viewer && principal in resource.org_viewer };

@id("link_github_installation:org:admin")
permit (principal, action == Action::"link_github_installation", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_admin && principal in resource.org_admin };

@id("link_github_user:authenticated")
permit (principal, action == Action::"link_github_user", resource)
when { principal is User || principal is ServiceAccount };

@id("link_inference_account:authenticated")
permit (principal, action == Action::"link_inference_account", resource)
when { principal is User || principal is ServiceAccount };

@id("link_thread_pull_request:project:editor")
permit (principal, action == Action::"link_thread_pull_request", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("link_thread_pull_request:thread:project:editor")
permit (principal is Thread, action == Action::"link_thread_pull_request", resource)
when { resource has project_editor && principal in resource.project_editor };

@id("list_all_orgs:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"list_all_orgs", resource);

@id("list_api_tokens:authenticated")
permit (principal, action == Action::"list_api_tokens", resource)
when { principal is User || principal is ServiceAccount };

@id("list_available_repos:project:owner")
permit (principal, action == Action::"list_available_repos", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_owner && principal in resource.project_owner };

@id("list_cluster_secrets:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"list_cluster_secrets", resource);

@id("list_devices:authenticated")
permit (principal, action == Action::"list_devices", resource)
when { principal is User || principal is ServiceAccount };

@id("list_github_installations:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"list_github_installations", resource);

@id("list_github_user_emails:authenticated")
permit (principal, action == Action::"list_github_user_emails", resource)
when { principal is User || principal is ServiceAccount };

@id("list_hosts:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"list_hosts", resource);

@id("list_inference_accounts:authenticated")
permit (principal, action == Action::"list_inference_accounts", resource)
when { principal is User || principal is ServiceAccount };

@id("list_inference_tokens:authenticated")
permit (principal, action == Action::"list_inference_tokens", resource)
when { principal is User || principal is ServiceAccount };

@id("list_invites:org:admin")
permit (principal, action == Action::"list_invites", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_admin && principal in resource.org_admin };

@id("list_machines:authenticated")
permit (principal, action == Action::"list_machines", resource)
when { principal is User || principal is ServiceAccount };

@id("list_machines:thread")
permit (principal in Role::"thread", action == Action::"list_machines", resource);

@id("list_mcp_interactions:project:viewer")
permit (principal, action == Action::"list_mcp_interactions", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("list_mcp_server_tools:authenticated")
permit (principal, action == Action::"list_mcp_server_tools", resource)
when { principal is User || principal is ServiceAccount };

@id("list_mcp_servers:org:viewer")
permit (principal, action == Action::"list_mcp_servers", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_viewer && principal in resource.org_viewer };

@id("list_node_hardware:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"list_node_hardware", resource);

@id("list_nodes:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"list_nodes", resource);

@id("list_oidc_identities:authenticated")
permit (principal, action == Action::"list_oidc_identities", resource)
when { principal is User || principal is ServiceAccount };

@id("list_op_connections:org:member")
permit (principal, action == Action::"list_op_connections", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_member && principal in resource.org_member };

@id("list_op_items:org:member")
permit (principal, action == Action::"list_op_items", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_member && principal in resource.org_member };

@id("list_org_github_installations:org:viewer")
permit (principal, action == Action::"list_org_github_installations", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_viewer && principal in resource.org_viewer };

@id("list_org_members:org:viewer")
permit (principal, action == Action::"list_org_members", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_viewer && principal in resource.org_viewer };

@id("list_org_service_accounts:org:admin")
permit (principal, action == Action::"list_org_service_accounts", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_admin && principal in resource.org_admin };

@id("list_orgs:authenticated")
permit (principal, action == Action::"list_orgs", resource)
when { principal is User || principal is ServiceAccount };

@id("list_passkeys:authenticated")
permit (principal, action == Action::"list_passkeys", resource)
when { principal is User || principal is ServiceAccount };

@id("list_project_machines:project:viewer")
permit (principal, action == Action::"list_project_machines", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("list_project_members:project:viewer")
permit (principal, action == Action::"list_project_members", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("list_project_repos:project:viewer")
permit (principal, action == Action::"list_project_repos", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("list_project_secrets:project:viewer")
permit (principal, action == Action::"list_project_secrets", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("list_project_service_accounts:project:viewer")
permit (principal, action == Action::"list_project_service_accounts", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("list_projects:authenticated")
permit (principal, action == Action::"list_projects", resource)
when { principal is User || principal is ServiceAccount };

@id("list_pull_request_files:project:viewer")
permit (principal, action == Action::"list_pull_request_files", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("list_secret_approvals:project:editor")
permit (principal, action == Action::"list_secret_approvals", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("list_secret_saves:project:editor")
permit (principal, action == Action::"list_secret_saves", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("list_service_account_api_tokens:org:admin")
permit (principal, action == Action::"list_service_account_api_tokens", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_admin && principal in resource.org_admin };

@id("list_service_account_api_tokens:project:owner")
permit (principal, action == Action::"list_service_account_api_tokens", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_owner && principal in resource.project_owner };

@id("list_sessions:authenticated")
permit (principal, action == Action::"list_sessions", resource)
when { principal is User || principal is ServiceAccount };

@id("list_side_chats:project:viewer")
permit (principal, action == Action::"list_side_chats", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("list_snapshot_pins:project:viewer")
permit (principal, action == Action::"list_snapshot_pins", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("list_subagents:project:viewer")
permit (principal, action == Action::"list_subagents", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("list_subagents:thread:project:viewer")
permit (principal is Thread, action == Action::"list_subagents", resource)
when { resource has project_viewer && principal in resource.project_viewer };

@id("list_thread_mcp_tools:project:editor")
permit (principal, action == Action::"list_thread_mcp_tools", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("list_thread_mcp_tools:thread:project:editor")
permit (principal is Thread, action == Action::"list_thread_mcp_tools", resource)
when { resource has project_editor && principal in resource.project_editor };

@id("list_thread_pull_requests:project:viewer")
permit (principal, action == Action::"list_thread_pull_requests", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("list_thread_pull_requests:thread:project:viewer")
permit (principal is Thread, action == Action::"list_thread_pull_requests", resource)
when { resource has project_viewer && principal in resource.project_viewer };

@id("list_threads:project:viewer")
permit (principal, action == Action::"list_threads", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("live_project_notes:project:viewer")
permit (principal, action == Action::"live_project_notes", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("liveness:public")
permit (principal, action == Action::"liveness", resource);

@id("machine_browser:project:editor")
permit (principal, action == Action::"machine_browser", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("machine_browser:thread:project:editor")
permit (principal is Thread, action == Action::"machine_browser", resource)
when { resource has project_editor && principal in resource.project_editor };

@id("machine_browser_page:project:editor")
permit (principal, action == Action::"machine_browser_page", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("machine_browser_page:thread:project:editor")
permit (principal is Thread, action == Action::"machine_browser_page", resource)
when { resource has project_editor && principal in resource.project_editor };

@id("machine_diff:project:viewer")
permit (principal, action == Action::"machine_diff", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("machine_diff:thread:project:viewer")
permit (principal is Thread, action == Action::"machine_diff", resource)
when { resource has project_viewer && principal in resource.project_viewer };

@id("machine_files:project:viewer")
permit (principal, action == Action::"machine_files", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("machine_files:thread:project:viewer")
permit (principal is Thread, action == Action::"machine_files", resource)
when { resource has project_viewer && principal in resource.project_viewer };

@id("machine_grep:project:viewer")
permit (principal, action == Action::"machine_grep", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("machine_grep:thread:project:viewer")
permit (principal is Thread, action == Action::"machine_grep", resource)
when { resource has project_viewer && principal in resource.project_viewer };

@id("machine_history:project:viewer")
permit (principal, action == Action::"machine_history", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("machine_history:thread:project:viewer")
permit (principal is Thread, action == Action::"machine_history", resource)
when { resource has project_viewer && principal in resource.project_viewer };

@id("machine_terminal:project:editor")
permit (principal, action == Action::"machine_terminal", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("mcp_authorization_metadata:public")
permit (principal, action == Action::"mcp_authorization_metadata", resource);

@id("mcp_oauth_callback:public")
permit (principal, action == Action::"mcp_oauth_callback", resource);

@id("mcp_resource_metadata:public")
permit (principal, action == Action::"mcp_resource_metadata", resource);

@id("mcp_resource_metadata_at_path:public")
permit (principal, action == Action::"mcp_resource_metadata_at_path", resource);

@id("message_subagent:project:editor")
permit (principal, action == Action::"message_subagent", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("message_subagent:thread:project:editor")
permit (principal is Thread, action == Action::"message_subagent", resource)
when { resource has project_editor && principal in resource.project_editor };

@id("mint_thread_token:agents")
permit (principal in Role::"agents", action == Action::"mint_thread_token", resource);

@id("mount_snapshot:project:viewer")
permit (principal, action == Action::"mount_snapshot", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("move_machine:project:editor")
permit (principal, action == Action::"move_machine", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("move_machine:thread:project:editor")
permit (principal is Thread, action == Action::"move_machine", resource)
when { resource has project_editor && principal in resource.project_editor };

@id("oidc_callback:public")
permit (principal, action == Action::"oidc_callback", resource);

@id("one_off_project:org:member")
permit (principal, action == Action::"one_off_project", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_member && principal in resource.org_member };

@id("open_thread_pull_request:project:editor")
permit (principal, action == Action::"open_thread_pull_request", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("open_thread_pull_request:thread:project:editor")
permit (principal is Thread, action == Action::"open_thread_pull_request", resource)
when { resource has project_editor && principal in resource.project_editor };

@id("operations_backup_now:cluster:operator")
permit (principal in Role::"cluster:operator", action == Action::"operations_backup_now", resource);

@id("operations_backups:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"operations_backups", resource);

@id("operations_postgres:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"operations_postgres", resource);

@id("operations_stores:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"operations_stores", resource);

@id("operations_test_store:cluster:operator")
permit (principal in Role::"cluster:operator", action == Action::"operations_test_store", resource);

@id("operations_version:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"operations_version", resource);

@id("operator_recovery:public")
permit (principal, action == Action::"operator_recovery", resource);

@id("org_audit:org:admin")
permit (principal, action == Action::"org_audit", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_admin && principal in resource.org_admin };

@id("pin_snapshot:project:viewer")
permit (principal, action == Action::"pin_snapshot", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("probe_mcp_server:org:admin")
permit (principal, action == Action::"probe_mcp_server", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_admin && principal in resource.org_admin };

@id("pull_request_events:project:viewer")
permit (principal, action == Action::"pull_request_events", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("put_git_settings:org:admin")
permit (principal, action == Action::"put_git_settings", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_admin && principal in resource.org_admin };

@id("put_pull_request_guide:project:editor")
permit (principal, action == Action::"put_pull_request_guide", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("put_pull_request_guide:thread:project:editor")
permit (principal is Thread, action == Action::"put_pull_request_guide", resource)
when { resource has project_editor && principal in resource.project_editor };

@id("put_secret_settings:project:owner")
permit (principal, action == Action::"put_secret_settings", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_owner && principal in resource.project_owner };

@id("reauth_inference_account:authenticated")
permit (principal, action == Action::"reauth_inference_account", resource)
when { principal is User || principal is ServiceAccount };

@id("rebalance_hosts:cluster:operator")
permit (principal in Role::"cluster:operator", action == Action::"rebalance_hosts", resource);

@id("regenerate_thread_title:project:editor")
permit (principal, action == Action::"regenerate_thread_title", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("register_mcp_client:public")
permit (principal, action == Action::"register_mcp_client", resource);

@id("rekey_cluster_secrets:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"rekey_cluster_secrets", resource);

@id("release_workstation_mount:project:editor")
permit (principal, action == Action::"release_workstation_mount", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("remove_cluster_secret:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"remove_cluster_secret", resource);

@id("remove_github_app:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"remove_github_app", resource);

@id("remove_host:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"remove_host", resource);

@id("remove_inference_account:authenticated")
permit (principal, action == Action::"remove_inference_account", resource)
when { principal is User || principal is ServiceAccount };

@id("remove_mcp_server:authenticated")
permit (principal, action == Action::"remove_mcp_server", resource)
when { principal is User || principal is ServiceAccount };

@id("remove_org_member:org:admin")
permit (principal, action == Action::"remove_org_member", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_admin && principal in resource.org_admin };

@id("remove_passkey:authenticated")
permit (principal, action == Action::"remove_passkey", resource)
when { principal is User || principal is ServiceAccount };

@id("remove_project_member:project:owner")
permit (principal, action == Action::"remove_project_member", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_owner && principal in resource.project_owner };

@id("remove_project_repo:project:owner")
permit (principal, action == Action::"remove_project_repo", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_owner && principal in resource.project_owner };

@id("rename_org:org:owner")
permit (principal, action == Action::"rename_org", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_owner && principal in resource.org_owner };

@id("rename_passkey:authenticated")
permit (principal, action == Action::"rename_passkey", resource)
when { principal is User || principal is ServiceAccount };

@id("rename_project:project:owner")
permit (principal, action == Action::"rename_project", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_owner && principal in resource.project_owner };

@id("replace_device:authenticated")
permit (principal, action == Action::"replace_device", resource)
when { principal is User || principal is ServiceAccount };

@id("reply_mcp_interaction:project:editor")
permit (principal, action == Action::"reply_mcp_interaction", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("request_thread_mcp:project:editor")
permit (principal, action == Action::"request_thread_mcp", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("request_thread_mcp:thread:project:editor")
permit (principal is Thread, action == Action::"request_thread_mcp", resource)
when { resource has project_editor && principal in resource.project_editor };

@id("restore_machine:project:editor")
permit (principal, action == Action::"restore_machine", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("restore_machine:thread:project:editor")
permit (principal is Thread, action == Action::"restore_machine", resource)
when { resource has project_editor && principal in resource.project_editor };

@id("resume_machine:project:editor")
permit (principal, action == Action::"resume_machine", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("resume_machine:thread:project:editor")
permit (principal is Thread, action == Action::"resume_machine", resource)
when { resource has project_editor && principal in resource.project_editor };

@id("retry_thread:project:editor")
permit (principal, action == Action::"retry_thread", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("reveal_cluster_secret:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"reveal_cluster_secret", resource);

@id("revoke_api_token:authenticated")
permit (principal, action == Action::"revoke_api_token", resource)
when { principal is User || principal is ServiceAccount };

@id("revoke_device:authenticated")
permit (principal, action == Action::"revoke_device", resource)
when { principal is User || principal is ServiceAccount };

@id("revoke_inference_token:authenticated")
permit (principal, action == Action::"revoke_inference_token", resource)
when { principal is User || principal is ServiceAccount };

@id("revoke_invite:org:admin")
permit (principal, action == Action::"revoke_invite", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_admin && principal in resource.org_admin };

@id("revoke_service_account_api_token:org:admin")
permit (principal, action == Action::"revoke_service_account_api_token", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_admin && principal in resource.org_admin };

@id("revoke_service_account_api_token:project:owner")
permit (principal, action == Action::"revoke_service_account_api_token", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_owner && principal in resource.project_owner };

@id("revoke_service_account_tokens:org:admin")
permit (principal, action == Action::"revoke_service_account_tokens", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_admin && principal in resource.org_admin };

@id("revoke_service_account_tokens:project:owner")
permit (principal, action == Action::"revoke_service_account_tokens", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_owner && principal in resource.project_owner };

@id("revoke_session:authenticated")
permit (principal, action == Action::"revoke_session", resource)
when { principal is User || principal is ServiceAccount };

@id("rollback_thread:project:editor")
permit (principal, action == Action::"rollback_thread", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("rotate_cluster_secret:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"rotate_cluster_secret", resource);

@id("save_machine_file:project:editor")
permit (principal, action == Action::"save_machine_file", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("search_threads:project:viewer")
permit (principal, action == Action::"search_threads", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("send_message:project:editor")
permit (principal, action == Action::"send_message", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("set_cluster_secret:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"set_cluster_secret", resource);

@id("set_default_inference_account:authenticated")
permit (principal, action == Action::"set_default_inference_account", resource)
when { principal is User || principal is ServiceAccount };

@id("set_machine_defaults:project:owner")
permit (principal, action == Action::"set_machine_defaults", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_owner && principal in resource.project_owner };

@id("set_machine_retention:project:editor")
permit (principal, action == Action::"set_machine_retention", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("set_mcp_header:authenticated")
permit (principal, action == Action::"set_mcp_header", resource)
when { principal is User || principal is ServiceAccount };

@id("set_org_member:org:admin")
permit (principal, action == Action::"set_org_member", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_admin && principal in resource.org_admin };

@id("set_project_member:project:owner")
permit (principal, action == Action::"set_project_member", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_owner && principal in resource.project_owner };

@id("set_pull_request_file_viewed:project:viewer")
permit (principal, action == Action::"set_pull_request_file_viewed", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("set_pull_request_stack:project:editor")
permit (principal, action == Action::"set_pull_request_stack", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("set_pull_request_stack:thread:project:editor")
permit (principal is Thread, action == Action::"set_pull_request_stack", resource)
when { resource has project_editor && principal in resource.project_editor };

@id("sign_out:public")
permit (principal, action == Action::"sign_out", resource);

@id("signal_machine:project:editor")
permit (principal, action == Action::"signal_machine", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("signal_machine:thread:project:editor")
permit (principal is Thread, action == Action::"signal_machine", resource)
when { resource has project_editor && principal in resource.project_editor };

@id("spawn_subagent:project:editor")
permit (principal, action == Action::"spawn_subagent", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("spawn_subagent:thread:project:editor")
permit (principal is Thread, action == Action::"spawn_subagent", resource)
when { resource has project_editor && principal in resource.project_editor };

@id("spin_down_machine:project:editor")
permit (principal, action == Action::"spin_down_machine", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("spin_down_machine:thread:project:editor")
permit (principal is Thread, action == Action::"spin_down_machine", resource)
when { resource has project_editor && principal in resource.project_editor };

@id("start_device_login:public")
permit (principal, action == Action::"start_device_login", resource);

@id("start_enrollment:public")
permit (principal, action == Action::"start_enrollment", resource);

@id("start_github_app_manifest:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"start_github_app_manifest", resource);

@id("start_github_user_link:authenticated")
permit (principal, action == Action::"start_github_user_link", resource)
when { principal is User || principal is ServiceAccount };

@id("start_oidc_enrollment:public")
permit (principal, action == Action::"start_oidc_enrollment", resource);

@id("start_oidc_link:authenticated")
permit (principal, action == Action::"start_oidc_link", resource)
when { principal is User || principal is ServiceAccount };

@id("start_oidc_reauth:authenticated")
permit (principal, action == Action::"start_oidc_reauth", resource)
when { principal is User || principal is ServiceAccount };

@id("start_oidc_sign_in:public")
permit (principal, action == Action::"start_oidc_sign_in", resource);

@id("start_passkey_reauth:authenticated")
permit (principal, action == Action::"start_passkey_reauth", resource)
when { principal is User || principal is ServiceAccount };

@id("start_passkey_registration:authenticated")
permit (principal, action == Action::"start_passkey_registration", resource)
when { principal is User || principal is ServiceAccount };

@id("start_passkey_sign_in:public")
permit (principal, action == Action::"start_passkey_sign_in", resource);

@id("start_web_login:public")
permit (principal, action == Action::"start_web_login", resource);

@id("steer_queued:project:editor")
permit (principal, action == Action::"steer_queued", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("steer_thread:project:editor")
permit (principal, action == Action::"steer_thread", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("submit_pull_request_review:project:editor")
permit (principal, action == Action::"submit_pull_request_review", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("take_over_thread:project:editor")
permit (principal, action == Action::"take_over_thread", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("takeover_mount:project:editor")
permit (principal, action == Action::"takeover_mount", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("test_inference_account:authenticated")
permit (principal, action == Action::"test_inference_account", resource)
when { principal is User || principal is ServiceAccount };

@id("thread_defaults:authenticated")
permit (principal, action == Action::"thread_defaults", resource)
when { principal is User || principal is ServiceAccount };

@id("thread_entries:project:viewer")
permit (principal, action == Action::"thread_entries", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("thread_events:project:viewer")
permit (principal, action == Action::"thread_events", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("thread_mcp_status:project:viewer")
permit (principal, action == Action::"thread_mcp_status", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("unarchive_thread:project:editor")
permit (principal, action == Action::"unarchive_thread", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("unbind_secret:project:owner")
permit (principal, action == Action::"unbind_secret", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_owner && principal in resource.project_owner };

@id("uncordon_host:cluster:operator")
permit (principal in Role::"cluster:operator", action == Action::"uncordon_host", resource);

@id("undo_clear:project:editor")
permit (principal, action == Action::"undo_clear", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("unlink_github_installation:org:admin")
permit (principal, action == Action::"unlink_github_installation", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_admin && principal in resource.org_admin };

@id("unlink_github_user:authenticated")
permit (principal, action == Action::"unlink_github_user", resource)
when { principal is User || principal is ServiceAccount };

@id("unlink_oidc_identity:authenticated")
permit (principal, action == Action::"unlink_oidc_identity", resource)
when { principal is User || principal is ServiceAccount };

@id("unlink_thread_pull_request:project:editor")
permit (principal, action == Action::"unlink_thread_pull_request", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("unpin_snapshot:project:viewer")
permit (principal, action == Action::"unpin_snapshot", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("update_device_info:authenticated")
permit (principal, action == Action::"update_device_info", resource)
when { principal is User || principal is ServiceAccount };

@id("update_github_user:authenticated")
permit (principal, action == Action::"update_github_user", resource)
when { principal is User || principal is ServiceAccount };

@id("update_inference_account:authenticated")
permit (principal, action == Action::"update_inference_account", resource)
when { principal is User || principal is ServiceAccount };

@id("update_limit_recovery:project:editor")
permit (principal, action == Action::"update_limit_recovery", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("update_mcp_server:authenticated")
permit (principal, action == Action::"update_mcp_server", resource)
when { principal is User || principal is ServiceAccount };

@id("update_op_connection:org:member")
permit (principal, action == Action::"update_op_connection", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_member && principal in resource.org_member };

@id("update_project_inference:project:owner")
permit (principal, action == Action::"update_project_inference", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_owner && principal in resource.project_owner };

@id("update_project_notes:project:editor")
permit (principal, action == Action::"update_project_notes", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("update_thread:project:editor")
permit (principal, action == Action::"update_thread", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("update_thread_state:project:viewer")
permit (principal, action == Action::"update_thread_state", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("version:public")
permit (principal, action == Action::"version", resource);

@id("whoami:public")
permit (principal, action == Action::"whoami", resource);

@id("withdraw_queued:project:editor")
permit (principal, action == Action::"withdraw_queued", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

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

// Sensitive actions need a recent strong sign-in (§18.2): a device key, which
// proves itself on every request, or a passkey or OIDC sign-in within
// `[auth] step_up`. A web session signed in by a device's code re-authenticates.
@id("sensitive-actions-need-fresh-auth")
forbid (
  principal is User,
  action in [
    Action::"approve_device_login",
    Action::"enroll_device",
    Action::"approve_web_login",
    Action::"link_inference_account",
    Action::"reauth_inference_account",
    Action::"connect_onepassword",
    Action::"remove_github_app",
    Action::"delete_project",
    Action::"remove_host",
    Action::"admit_host",
    Action::"remove_passkey",
    Action::"unlink_oidc_identity",
    Action::"create_invite",
    Action::"create_recovery_link",
    Action::"fs_org_shred",
    Action::"reveal_cluster_secret"
  ],
  resource
)
unless {
  ["device_key", "passkey", "oidc"].contains(context.auth_method) &&
  context.auth_age_seconds < context.step_up_seconds
};

// A new credential needs a recent sign-in of any kind, so a user signed in by
// a device's code can add their first passkey.
@id("new-credentials-need-fresh-auth")
forbid (
  principal is User,
  action in [Action::"start_passkey_registration", Action::"start_oidc_link"],
  resource
)
unless { context.auth_age_seconds < context.step_up_seconds };

// An API token makes no credentials, more tokens included: each is narrower
// than what it came from (§18.4), and one that renewed itself would never
// expire. Nor is it a fresh sign-in for the sensitive actions above.
@id("api-tokens-make-no-credentials")
forbid (
  principal,
  action in [
    Action::"create_api_token",
    Action::"enroll_device",
    Action::"replace_device",
    Action::"create_service_account_api_token",
    Action::"create_service_account_token",
    Action::"start_passkey_registration",
    Action::"finish_passkey_registration",
    Action::"start_passkey_reauth",
    Action::"finish_passkey_reauth",
    Action::"start_oidc_link",
    Action::"start_oidc_reauth"
  ],
  resource
)
when { context.auth_method == "api_token" };

// Pins belong to people, and workstation mounts require their enrolled device.
// Reject bearer tokens before extracting the transport's authenticated peer.
@id("api-tokens-manage-no-human-storage")
forbid (
  principal,
  action in [
    Action::"pin_snapshot",
    Action::"unpin_snapshot",
    Action::"list_snapshot_pins",
    Action::"mount_snapshot",
    Action::"takeover_mount",
    Action::"release_workstation_mount",
    Action::"fs_org_shred"
  ],
  resource
)
when { context.auth_method == "api_token" };

// Nor does a service account mint itself API tokens.
@id("service-accounts-mint-no-api-tokens")
forbid (
  principal is ServiceAccount,
  action == Action::"create_service_account_api_token",
  resource
);

// An operator key (§4.4) reaches the cluster API only to drain a node before
// a rollout reboots it, to take it back after, and to rebalance the hosts
// after the last node (§9.6).
@id("operator-keys-only-drain-nodes")
forbid (principal is Operator, action, resource)
unless {
  action in [
    Action::"list_nodes",
    Action::"list_hosts",
    Action::"get_host",
    Action::"cordon_host",
    Action::"uncordon_host",
    Action::"drain_host",
    Action::"rebalance_hosts",
    Action::"get_rebalance"
  ]
};
