// Generated from the x-roles in api/openapi/cluster.json by `cargo xtask codegen`. Do not edit.

@id("abort_thread:project:editor")
permit (principal, action == Action::"abort_thread", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("act_on_pull_request:project:editor")
permit (principal, action == Action::"act_on_pull_request", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("add_board_card:project:editor")
permit (principal, action == Action::"add_board_card", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("add_board_card_dependency:project:editor")
permit (principal, action == Action::"add_board_card_dependency", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("add_board_column:project:editor")
permit (principal, action == Action::"add_board_column", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("add_mcp_server:org:admin")
permit (principal, action == Action::"add_mcp_server", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_admin && principal in resource.org_admin };

@id("add_project_linear_team:project:owner")
permit (principal, action == Action::"add_project_linear_team", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_owner && principal in resource.project_owner };

@id("add_project_repo:project:owner")
permit (principal, action == Action::"add_project_repo", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_owner && principal in resource.project_owner };

@id("admit_host:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"admit_host", resource);

@id("agent_add_card:project:editor")
permit (principal, action == Action::"agent_add_card", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("agent_add_card:thread:project:editor")
permit (principal is Thread, action == Action::"agent_add_card", resource)
when { resource has project_editor && principal in resource.project_editor };

@id("agent_board:project:viewer")
permit (principal, action == Action::"agent_board", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("agent_board:thread:project:viewer")
permit (principal is Thread, action == Action::"agent_board", resource)
when { resource has project_viewer && principal in resource.project_viewer };

@id("agent_boards:project:viewer")
permit (principal, action == Action::"agent_boards", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("agent_boards:thread:project:viewer")
permit (principal is Thread, action == Action::"agent_boards", resource)
when { resource has project_viewer && principal in resource.project_viewer };

@id("agent_depend:project:editor")
permit (principal, action == Action::"agent_depend", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("agent_depend:thread:project:editor")
permit (principal is Thread, action == Action::"agent_depend", resource)
when { resource has project_editor && principal in resource.project_editor };

@id("agent_edit_card:project:editor")
permit (principal, action == Action::"agent_edit_card", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("agent_edit_card:thread:project:editor")
permit (principal is Thread, action == Action::"agent_edit_card", resource)
when { resource has project_editor && principal in resource.project_editor };

@id("agent_message_card:project:editor")
permit (principal, action == Action::"agent_message_card", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("agent_message_card:thread:project:editor")
permit (principal is Thread, action == Action::"agent_message_card", resource)
when { resource has project_editor && principal in resource.project_editor };

@id("agent_move_card:project:editor")
permit (principal, action == Action::"agent_move_card", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("agent_move_card:thread:project:editor")
permit (principal is Thread, action == Action::"agent_move_card", resource)
when { resource has project_editor && principal in resource.project_editor };

@id("agent_read_card:project:viewer")
permit (principal, action == Action::"agent_read_card", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("agent_read_card:thread:project:viewer")
permit (principal is Thread, action == Action::"agent_read_card", resource)
when { resource has project_viewer && principal in resource.project_viewer };

@id("agent_start_card:project:editor")
permit (principal, action == Action::"agent_start_card", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("agent_start_card:thread:project:editor")
permit (principal is Thread, action == Action::"agent_start_card", resource)
when { resource has project_editor && principal in resource.project_editor };

@id("agent_step_done:project:editor")
permit (principal, action == Action::"agent_step_done", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("agent_step_done:thread:project:editor")
permit (principal is Thread, action == Action::"agent_step_done", resource)
when { resource has project_editor && principal in resource.project_editor };

@id("agent_stop_card:project:editor")
permit (principal, action == Action::"agent_stop_card", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("agent_stop_card:thread:project:editor")
permit (principal is Thread, action == Action::"agent_stop_card", resource)
when { resource has project_editor && principal in resource.project_editor };

@id("answer_question:project:editor")
permit (principal, action == Action::"answer_question", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("archive_thread:project:editor")
permit (principal, action == Action::"archive_thread", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("assistant_context:authenticated")
permit (principal, action == Action::"assistant_context", resource)
when { principal is User || principal is ServiceAccount };

@id("assistant_context:thread")
permit (principal in Role::"thread", action == Action::"assistant_context", resource);

@id("assistant_events:authenticated")
permit (principal, action == Action::"assistant_events", resource)
when { principal is User || principal is ServiceAccount };

@id("assistant_gate:thread")
permit (principal in Role::"thread", action == Action::"assistant_gate", resource);

@id("assistant_memory_revisions:authenticated")
permit (principal, action == Action::"assistant_memory_revisions", resource)
when { principal is User || principal is ServiceAccount };

@id("assistant_notice_feedback:authenticated")
permit (principal, action == Action::"assistant_notice_feedback", resource)
when { principal is User || principal is ServiceAccount };

@id("attach_machine:project:editor")
permit (principal, action == Action::"attach_machine", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("attach_machine:thread:project:editor")
permit (principal is Thread, action == Action::"attach_machine", resource)
when { resource has project_editor && principal in resource.project_editor };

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

@id("cancel_assistant_timer:authenticated")
permit (principal, action == Action::"cancel_assistant_timer", resource)
when { principal is User || principal is ServiceAccount };

@id("cancel_assistant_timer:thread")
permit (principal in Role::"thread", action == Action::"cancel_assistant_timer", resource);

@id("cancel_assistant_watch:authenticated")
permit (principal, action == Action::"cancel_assistant_watch", resource)
when { principal is User || principal is ServiceAccount };

@id("cancel_assistant_watch:thread")
permit (principal in Role::"thread", action == Action::"cancel_assistant_watch", resource);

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

@id("claim_redirect:authenticated")
permit (principal, action == Action::"claim_redirect", resource)
when { principal is User || principal is ServiceAccount };

@id("clear_push_token:authenticated")
permit (principal, action == Action::"clear_push_token", resource)
when { principal is User || principal is ServiceAccount };

@id("clear_thread:project:editor")
permit (principal, action == Action::"clear_thread", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("cluster_audit:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"cluster_audit", resource);

@id("compact_thread:project:editor")
permit (principal, action == Action::"compact_thread", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("confirm_assistant_grant:authenticated")
permit (principal, action == Action::"confirm_assistant_grant", resource)
when { principal is User || principal is ServiceAccount };

@id("connect_linear:org:admin")
permit (principal, action == Action::"connect_linear", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_admin && principal in resource.org_admin };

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

@id("create_api_key:authenticated")
permit (principal, action == Action::"create_api_key", resource)
when { principal is User || principal is ServiceAccount };

@id("create_board:project:editor")
permit (principal, action == Action::"create_board", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("create_board_source:project:editor")
permit (principal, action == Action::"create_board_source", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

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

@id("create_service_account_api_key:org:admin")
permit (principal, action == Action::"create_service_account_api_key", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_admin && principal in resource.org_admin };

@id("create_service_account_api_key:project:owner")
permit (principal, action == Action::"create_service_account_api_key", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_owner && principal in resource.project_owner };

@id("create_thread:project:editor")
permit (principal, action == Action::"create_thread", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("create_trigger:project:editor")
permit (principal, action == Action::"create_trigger", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("decide_approval:project:editor")
permit (principal, action == Action::"decide_approval", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("decide_assistant_proposal:authenticated")
permit (principal, action == Action::"decide_assistant_proposal", resource)
when { principal is User || principal is ServiceAccount };

@id("decide_secret_approval:project:editor")
permit (principal, action == Action::"decide_secret_approval", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("decide_secret_save:project:editor")
permit (principal, action == Action::"decide_secret_save", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("delegate_message:thread")
permit (principal in Role::"thread", action == Action::"delegate_message", resource);

@id("delegate_thread:thread")
permit (principal in Role::"thread", action == Action::"delegate_thread", resource);

@id("delete_assistant_memory:authenticated")
permit (principal, action == Action::"delete_assistant_memory", resource)
when { principal is User || principal is ServiceAccount };

@id("delete_assistant_memory:thread")
permit (principal in Role::"thread", action == Action::"delete_assistant_memory", resource);

@id("delete_board:project:editor")
permit (principal, action == Action::"delete_board", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("delete_board_card:project:editor")
permit (principal, action == Action::"delete_board_card", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("delete_board_column:project:editor")
permit (principal, action == Action::"delete_board_column", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("delete_board_source:project:editor")
permit (principal, action == Action::"delete_board_source", resource)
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

@id("delete_trigger:project:editor")
permit (principal, action == Action::"delete_trigger", resource)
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

@id("disable_assistant:authenticated")
permit (principal, action == Action::"disable_assistant", resource)
when { principal is User || principal is ServiceAccount };

@id("disable_user:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"disable_user", resource);

@id("disconnect_linear:org:admin")
permit (principal, action == Action::"disconnect_linear", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_admin && principal in resource.org_admin };

@id("disconnect_mcp_server:authenticated")
permit (principal, action == Action::"disconnect_mcp_server", resource)
when { principal is User || principal is ServiceAccount };

@id("disconnect_onepassword:org:member")
permit (principal, action == Action::"disconnect_onepassword", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_member && principal in resource.org_member };

@id("drain_host:cluster:operator")
permit (principal in Role::"cluster:operator", action == Action::"drain_host", resource);

@id("edit_assistant_memory:authenticated")
permit (principal, action == Action::"edit_assistant_memory", resource)
when { principal is User || principal is ServiceAccount };

@id("edit_assistant_memory:thread")
permit (principal in Role::"thread", action == Action::"edit_assistant_memory", resource);

@id("edit_queued:project:editor")
permit (principal, action == Action::"edit_queued", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("enable_assistant:authenticated")
permit (principal, action == Action::"enable_assistant", resource)
when { principal is User || principal is ServiceAccount };

@id("enable_user:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"enable_user", resource);

@id("enroll_device:authenticated")
permit (principal, action == Action::"enroll_device", resource)
when { principal is User || principal is ServiceAccount };

@id("enter_inference_login_code:authenticated")
permit (principal, action == Action::"enter_inference_login_code", resource)
when { principal is User || principal is ServiceAccount };

@id("flag_assistant_review:authenticated")
permit (principal, action == Action::"flag_assistant_review", resource)
when { principal is User || principal is ServiceAccount };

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

@id("get_assistant:authenticated")
permit (principal, action == Action::"get_assistant", resource)
when { principal is User || principal is ServiceAccount };

@id("get_assistant:thread")
permit (principal in Role::"thread", action == Action::"get_assistant", resource);

@id("get_board:project:viewer")
permit (principal, action == Action::"get_board", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("get_board_notice_settings:authenticated")
permit (principal, action == Action::"get_board_notice_settings", resource)
when { principal is User || principal is ServiceAccount };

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

@id("get_trigger:project:viewer")
permit (principal, action == Action::"get_trigger", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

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

@id("list_api_keys:authenticated")
permit (principal, action == Action::"list_api_keys", resource)
when { principal is User || principal is ServiceAccount };

@id("list_assistant_grants:authenticated")
permit (principal, action == Action::"list_assistant_grants", resource)
when { principal is User || principal is ServiceAccount };

@id("list_assistant_grants:thread")
permit (principal in Role::"thread", action == Action::"list_assistant_grants", resource);

@id("list_assistant_memory:authenticated")
permit (principal, action == Action::"list_assistant_memory", resource)
when { principal is User || principal is ServiceAccount };

@id("list_assistant_memory:thread")
permit (principal in Role::"thread", action == Action::"list_assistant_memory", resource);

@id("list_assistant_notices:authenticated")
permit (principal, action == Action::"list_assistant_notices", resource)
when { principal is User || principal is ServiceAccount };

@id("list_assistant_notices:thread")
permit (principal in Role::"thread", action == Action::"list_assistant_notices", resource);

@id("list_assistant_proposals:authenticated")
permit (principal, action == Action::"list_assistant_proposals", resource)
when { principal is User || principal is ServiceAccount };

@id("list_assistant_proposals:thread")
permit (principal in Role::"thread", action == Action::"list_assistant_proposals", resource);

@id("list_assistant_reviews:authenticated")
permit (principal, action == Action::"list_assistant_reviews", resource)
when { principal is User || principal is ServiceAccount };

@id("list_assistant_runs:authenticated")
permit (principal, action == Action::"list_assistant_runs", resource)
when { principal is User || principal is ServiceAccount };

@id("list_assistant_runs:thread")
permit (principal in Role::"thread", action == Action::"list_assistant_runs", resource);

@id("list_assistant_timers:authenticated")
permit (principal, action == Action::"list_assistant_timers", resource)
when { principal is User || principal is ServiceAccount };

@id("list_assistant_timers:thread")
permit (principal in Role::"thread", action == Action::"list_assistant_timers", resource);

@id("list_assistant_watches:authenticated")
permit (principal, action == Action::"list_assistant_watches", resource)
when { principal is User || principal is ServiceAccount };

@id("list_assistant_watches:thread")
permit (principal in Role::"thread", action == Action::"list_assistant_watches", resource);

@id("list_available_repos:project:owner")
permit (principal, action == Action::"list_available_repos", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_owner && principal in resource.project_owner };

@id("list_board_notices:authenticated")
permit (principal, action == Action::"list_board_notices", resource)
when { principal is User || principal is ServiceAccount };

@id("list_board_sources:project:viewer")
permit (principal, action == Action::"list_board_sources", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("list_boards:project:viewer")
permit (principal, action == Action::"list_boards", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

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

@id("list_linear_team_states:project:viewer")
permit (principal, action == Action::"list_linear_team_states", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("list_linear_workspace_teams:org:member")
permit (principal, action == Action::"list_linear_workspace_teams", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_member && principal in resource.org_member };

@id("list_linear_workspaces:org:viewer")
permit (principal, action == Action::"list_linear_workspaces", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_viewer && principal in resource.org_viewer };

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

@id("list_project_linear_teams:project:viewer")
permit (principal, action == Action::"list_project_linear_teams", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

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

@id("list_service_account_api_keys:org:admin")
permit (principal, action == Action::"list_service_account_api_keys", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_admin && principal in resource.org_admin };

@id("list_service_account_api_keys:project:owner")
permit (principal, action == Action::"list_service_account_api_keys", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_owner && principal in resource.project_owner };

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

@id("list_trigger_runs:project:viewer")
permit (principal, action == Action::"list_trigger_runs", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("list_triggers:project:viewer")
permit (principal, action == Action::"list_triggers", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("list_users:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"list_users", resource);

@id("list_watched_threads:thread")
permit (principal in Role::"thread", action == Action::"list_watched_threads", resource);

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

@id("machine_package_refusals:project:viewer")
permit (principal, action == Action::"machine_package_refusals", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("machine_package_refusals:thread:project:viewer")
permit (principal is Thread, action == Action::"machine_package_refusals", resource)
when { resource has project_viewer && principal in resource.project_viewer };

@id("machine_terminal:project:editor")
permit (principal, action == Action::"machine_terminal", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("mcp_oauth_callback:public")
permit (principal, action == Action::"mcp_oauth_callback", resource);

@id("mcp_oauth_claim:authenticated")
permit (principal, action == Action::"mcp_oauth_claim", resource)
when { principal is User || principal is ServiceAccount };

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

@id("notify:thread")
permit (principal in Role::"thread", action == Action::"notify", resource);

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

@id("org_events:org:viewer")
permit (principal, action == Action::"org_events", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_viewer && principal in resource.org_viewer };

@id("pin_snapshot:project:viewer")
permit (principal, action == Action::"pin_snapshot", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("probe_mcp_server:org:admin")
permit (principal, action == Action::"probe_mcp_server", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_admin && principal in resource.org_admin };

@id("propose_assistant_instructions:thread")
permit (principal in Role::"thread", action == Action::"propose_assistant_instructions", resource);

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

@id("read_assistant_memory:authenticated")
permit (principal, action == Action::"read_assistant_memory", resource)
when { principal is User || principal is ServiceAccount };

@id("read_assistant_memory:thread")
permit (principal in Role::"thread", action == Action::"read_assistant_memory", resource);

@id("read_assistant_notice:authenticated")
permit (principal, action == Action::"read_assistant_notice", resource)
when { principal is User || principal is ServiceAccount };

@id("read_watched_thread:thread")
permit (principal in Role::"thread", action == Action::"read_watched_thread", resource);

@id("reauth_inference_account:authenticated")
permit (principal, action == Action::"reauth_inference_account", resource)
when { principal is User || principal is ServiceAccount };

@id("rebalance_hosts:cluster:operator")
permit (principal in Role::"cluster:operator", action == Action::"rebalance_hosts", resource);

@id("redeem_enrollment:public")
permit (principal, action == Action::"redeem_enrollment", resource);

@id("redeem_inference_reset:authenticated")
permit (principal, action == Action::"redeem_inference_reset", resource)
when { principal is User || principal is ServiceAccount };

@id("refresh_inference_usage:authenticated")
permit (principal, action == Action::"refresh_inference_usage", resource)
when { principal is User || principal is ServiceAccount };

@id("regenerate_thread_title:project:editor")
permit (principal, action == Action::"regenerate_thread_title", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("rekey_cluster_secrets:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"rekey_cluster_secrets", resource);

@id("rekey_inference:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"rekey_inference", resource);

@id("rekey_integrations:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"rekey_integrations", resource);

@id("rekey_onepassword:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"rekey_onepassword", resource);

@id("release_workstation_mount:project:editor")
permit (principal, action == Action::"release_workstation_mount", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("remove_board_card_dependency:project:editor")
permit (principal, action == Action::"remove_board_card_dependency", resource)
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

@id("remove_project_linear_team:project:owner")
permit (principal, action == Action::"remove_project_linear_team", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_owner && principal in resource.project_owner };

@id("remove_project_member:project:owner")
permit (principal, action == Action::"remove_project_member", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_owner && principal in resource.project_owner };

@id("remove_project_repo:project:owner")
permit (principal, action == Action::"remove_project_repo", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_owner && principal in resource.project_owner };

@id("rename_board:project:editor")
permit (principal, action == Action::"rename_board", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("rename_org:org:owner")
permit (principal, action == Action::"rename_org", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_owner && principal in resource.org_owner };

@id("rename_project:project:owner")
permit (principal, action == Action::"rename_project", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_owner && principal in resource.project_owner };

@id("replace_device:authenticated")
permit (principal, action == Action::"replace_device", resource)
when { principal is User || principal is ServiceAccount };

@id("reply_mcp_interaction:project:editor")
permit (principal, action == Action::"reply_mcp_interaction", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("request_assistant_grant:thread")
permit (principal in Role::"thread", action == Action::"request_assistant_grant", resource);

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

@id("review_board_card:project:editor")
permit (principal, action == Action::"review_board_card", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("revoke_api_key:authenticated")
permit (principal, action == Action::"revoke_api_key", resource)
when { principal is User || principal is ServiceAccount };

@id("revoke_assistant_grant:authenticated")
permit (principal, action == Action::"revoke_assistant_grant", resource)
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

@id("revoke_my_tokens:authenticated")
permit (principal, action == Action::"revoke_my_tokens", resource)
when { principal is User || principal is ServiceAccount };

@id("revoke_project_tokens:project:owner")
permit (principal, action == Action::"revoke_project_tokens", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_owner && principal in resource.project_owner };

@id("revoke_service_account_api_key:org:admin")
permit (principal, action == Action::"revoke_service_account_api_key", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_admin && principal in resource.org_admin };

@id("revoke_service_account_api_key:project:owner")
permit (principal, action == Action::"revoke_service_account_api_key", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_owner && principal in resource.project_owner };

@id("revoke_service_account_keys:org:admin")
permit (principal, action == Action::"revoke_service_account_keys", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_admin && principal in resource.org_admin };

@id("revoke_service_account_keys:project:owner")
permit (principal, action == Action::"revoke_service_account_keys", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_owner && principal in resource.project_owner };

@id("rollback_thread:project:editor")
permit (principal, action == Action::"rollback_thread", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("rotate_cluster_secret:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"rotate_cluster_secret", resource);

@id("rotate_trigger_secret:project:editor")
permit (principal, action == Action::"rotate_trigger_secret", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("run_trigger:project:editor")
permit (principal, action == Action::"run_trigger", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("save_machine_file:project:editor")
permit (principal, action == Action::"save_machine_file", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("search_project_issues:project:viewer")
permit (principal, action == Action::"search_project_issues", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("search_threads:project:viewer")
permit (principal, action == Action::"search_threads", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("send_message:project:editor")
permit (principal, action == Action::"send_message", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("set_assistant_timer:authenticated")
permit (principal, action == Action::"set_assistant_timer", resource)
when { principal is User || principal is ServiceAccount };

@id("set_assistant_timer:thread")
permit (principal in Role::"thread", action == Action::"set_assistant_timer", resource);

@id("set_assistant_watch:authenticated")
permit (principal, action == Action::"set_assistant_watch", resource)
when { principal is User || principal is ServiceAccount };

@id("set_assistant_watch:thread")
permit (principal in Role::"thread", action == Action::"set_assistant_watch", resource);

@id("set_board_card_issue_state:project:editor")
permit (principal, action == Action::"set_board_card_issue_state", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("set_board_notice_settings:authenticated")
permit (principal, action == Action::"set_board_notice_settings", resource)
when { principal is User || principal is ServiceAccount };

@id("set_cluster_role:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"set_cluster_role", resource);

@id("set_cluster_secret:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"set_cluster_secret", resource);

@id("set_default_inference_account:authenticated")
permit (principal, action == Action::"set_default_inference_account", resource)
when { principal is User || principal is ServiceAccount };

@id("set_linear_webhook_secret:org:admin")
permit (principal, action == Action::"set_linear_webhook_secret", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_admin && principal in resource.org_admin };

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

@id("set_push_token:authenticated")
permit (principal, action == Action::"set_push_token", resource)
when { principal is User || principal is ServiceAccount };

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

@id("start_board_card:project:editor")
permit (principal, action == Action::"start_board_card", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("start_github_app_manifest:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"start_github_app_manifest", resource);

@id("start_github_user_link:authenticated")
permit (principal, action == Action::"start_github_user_link", resource)
when { principal is User || principal is ServiceAccount };

@id("steer_queued:project:editor")
permit (principal, action == Action::"steer_queued", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("steer_thread:project:editor")
permit (principal, action == Action::"steer_thread", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("submit_pull_request_review:project:editor")
permit (principal, action == Action::"submit_pull_request_review", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("sync_board_source:project:editor")
permit (principal, action == Action::"sync_board_source", resource)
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

@id("test_push:authenticated")
permit (principal, action == Action::"test_push", resource)
when { principal is User || principal is ServiceAccount };

@id("thread_board_cards:project:viewer")
permit (principal, action == Action::"thread_board_cards", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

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

@id("undo_assistant_review:authenticated")
permit (principal, action == Action::"undo_assistant_review", resource)
when { principal is User || principal is ServiceAccount };

@id("undo_clear:project:editor")
permit (principal, action == Action::"undo_clear", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("unlink_github_installation:org:admin")
permit (principal, action == Action::"unlink_github_installation", resource)
when { (principal is User || principal is ServiceAccount) && resource has org_admin && principal in resource.org_admin };

@id("unlink_github_user:authenticated")
permit (principal, action == Action::"unlink_github_user", resource)
when { principal is User || principal is ServiceAccount };

@id("unlink_thread_pull_request:project:editor")
permit (principal, action == Action::"unlink_thread_pull_request", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("unpin_snapshot:project:viewer")
permit (principal, action == Action::"unpin_snapshot", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("unread_assistant_notice:authenticated")
permit (principal, action == Action::"unread_assistant_notice", resource)
when { principal is User || principal is ServiceAccount };

@id("update_assistant:authenticated")
permit (principal, action == Action::"update_assistant", resource)
when { principal is User || principal is ServiceAccount };

@id("update_assistant_timer:authenticated")
permit (principal, action == Action::"update_assistant_timer", resource)
when { principal is User || principal is ServiceAccount };

@id("update_assistant_timer:thread")
permit (principal in Role::"thread", action == Action::"update_assistant_timer", resource);

@id("update_board_card:project:editor")
permit (principal, action == Action::"update_board_card", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("update_board_column:project:editor")
permit (principal, action == Action::"update_board_column", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("update_board_source:project:editor")
permit (principal, action == Action::"update_board_source", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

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

@id("update_project_settings:project:owner")
permit (principal, action == Action::"update_project_settings", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_owner && principal in resource.project_owner };

@id("update_thread:project:editor")
permit (principal, action == Action::"update_thread", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("update_thread_state:project:viewer")
permit (principal, action == Action::"update_thread_state", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_viewer && principal in resource.project_viewer };

@id("update_trigger:project:editor")
permit (principal, action == Action::"update_trigger", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("version:public")
permit (principal, action == Action::"version", resource);

@id("wake_assistant:authenticated")
permit (principal, action == Action::"wake_assistant", resource)
when { principal is User || principal is ServiceAccount };

@id("whoami:public")
permit (principal, action == Action::"whoami", resource);

@id("withdraw_queued:project:editor")
permit (principal, action == Action::"withdraw_queued", resource)
when { (principal is User || principal is ServiceAccount) && resource has project_editor && principal in resource.project_editor };

@id("write_assistant_memory:authenticated")
permit (principal, action == Action::"write_assistant_memory", resource)
when { principal is User || principal is ServiceAccount };

@id("write_assistant_memory:thread")
permit (principal in Role::"thread", action == Action::"write_assistant_memory", resource);

// Hand-written rules (crates/api/src/auth/cluster.rules.cedar).

// Sensitive actions need a person's device key (§18.2), which proves itself on
// every request: not an API key, and not a model calling tools through
// `/mcp`.
@id("sensitive-actions-need-a-device")
forbid (
  principal is User,
  action in [
    Action::"enroll_device",
    Action::"link_inference_account",
    Action::"reauth_inference_account",
    Action::"connect_onepassword",
    Action::"remove_github_app",
    Action::"delete_project",
    Action::"delete_org",
    Action::"remove_host",
    Action::"admit_host",
    Action::"create_invite",
    Action::"create_recovery_link",
    Action::"fs_org_shred",
    Action::"reveal_cluster_secret",
    Action::"disable_user",
    Action::"enable_user",
    Action::"set_cluster_role"
  ],
  resource
)
unless { context.auth_method == "device_key" };

// An API key makes no credentials, more keys included: each is narrower than
// what it came from (§18.4), and one that renewed itself would never expire.
// Neither does a tool call through `/mcp`, whatever device it came from.
@id("api-keys-make-no-credentials")
forbid (
  principal,
  action in [
    Action::"create_api_key",
    Action::"enroll_device",
    Action::"replace_device",
    Action::"create_service_account_api_key"
  ],
  resource
)
when { ["api_key", "mcp"].contains(context.auth_method) };

// Pins belong to people, and workstation mounts, shredding an org's keys and
// deleting an org (which shreds them) require their enrolled device, not an
// API key.
@id("api-keys-manage-no-human-storage")
forbid (
  principal,
  action in [
    Action::"pin_snapshot",
    Action::"unpin_snapshot",
    Action::"list_snapshot_pins",
    Action::"mount_snapshot",
    Action::"takeover_mount",
    Action::"release_workstation_mount",
    Action::"fs_org_shred",
    Action::"delete_org"
  ],
  resource
)
when { context.auth_method == "api_key" };

// Nor does a service account give itself API keys.
@id("service-accounts-make-no-api-keys")
forbid (
  principal is ServiceAccount,
  action == Action::"create_service_account_api_key",
  resource
);

// An operator key (§4.4) reaches the cluster API only to check its health, to
// drain a node before a rollout reboots it, to take it back after, and to
// rebalance the hosts after the last node (§9.6).
@id("operator-keys-only-drain-nodes")
forbid (principal is Operator, action, resource)
unless {
  action in [
    Action::"health",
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

// An assistant is its person's alone (docs/assistant.md §6.9): no one else
// reads or steers its home thread or runs, org owners, org admins and
// cluster admins included, and no service account does.
@id("an-assistant-is-its-persons-alone")
forbid (principal is User, action, resource is Thread)
when { resource has assistant_of && principal != resource.assistant_of };

@id("service-accounts-reach-no-assistant")
forbid (principal is ServiceAccount, action, resource is Thread)
when { resource has assistant_of };
