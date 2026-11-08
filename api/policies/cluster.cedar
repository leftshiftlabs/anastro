// Generated from the x-roles in api/openapi/cluster.json by `cargo xtask codegen`. Do not edit.

@id("approve_device_login:authenticated")
permit (principal is User, action == Action::"approve_device_login", resource);

@id("create_inference_token:authenticated")
permit (principal is User, action == Action::"create_inference_token", resource);

@id("device_login_status:public")
permit (principal, action == Action::"device_login_status", resource);

@id("get_inference_account:authenticated")
permit (principal is User, action == Action::"get_inference_account", resource);

@id("get_inference_login:authenticated")
permit (principal is User, action == Action::"get_inference_login", resource);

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

@id("link_inference_account:authenticated")
permit (principal is User, action == Action::"link_inference_account", resource);

@id("list_devices:authenticated")
permit (principal is User, action == Action::"list_devices", resource);

@id("list_inference_accounts:authenticated")
permit (principal is User, action == Action::"list_inference_accounts", resource);

@id("list_inference_tokens:authenticated")
permit (principal is User, action == Action::"list_inference_tokens", resource);

@id("list_nodes:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"list_nodes", resource);

@id("reauth_inference_account:authenticated")
permit (principal is User, action == Action::"reauth_inference_account", resource);

@id("remove_inference_account:authenticated")
permit (principal is User, action == Action::"remove_inference_account", resource);

@id("revoke_device:authenticated")
permit (principal is User, action == Action::"revoke_device", resource);

@id("revoke_inference_token:authenticated")
permit (principal is User, action == Action::"revoke_inference_token", resource);

@id("set_default_inference_account:authenticated")
permit (principal is User, action == Action::"set_default_inference_account", resource);

@id("start_device_login:public")
permit (principal, action == Action::"start_device_login", resource);

@id("test_inference_account:authenticated")
permit (principal is User, action == Action::"test_inference_account", resource);

@id("update_inference_account:authenticated")
permit (principal is User, action == Action::"update_inference_account", resource);

@id("version:public")
permit (principal, action == Action::"version", resource);

@id("whoami:public")
permit (principal, action == Action::"whoami", resource);
