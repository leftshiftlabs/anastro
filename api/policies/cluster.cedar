// Generated from the x-roles in api/openapi/cluster.json by `cargo xtask codegen`. Do not edit.

@id("abort_thread:authenticated")
permit (principal is User, action == Action::"abort_thread", resource);

@id("approve_device_login:authenticated")
permit (principal is User, action == Action::"approve_device_login", resource);

@id("archive_thread:authenticated")
permit (principal is User, action == Action::"archive_thread", resource);

@id("create_thread:authenticated")
permit (principal is User, action == Action::"create_thread", resource);

@id("decide_approval:authenticated")
permit (principal is User, action == Action::"decide_approval", resource);

@id("device_login_status:public")
permit (principal, action == Action::"device_login_status", resource);

@id("fork_thread:authenticated")
permit (principal is User, action == Action::"fork_thread", resource);

@id("get_thread:authenticated")
permit (principal is User, action == Action::"get_thread", resource);

@id("health:public")
permit (principal, action == Action::"health", resource);

@id("list_devices:authenticated")
permit (principal is User, action == Action::"list_devices", resource);

@id("list_nodes:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"list_nodes", resource);

@id("list_threads:authenticated")
permit (principal is User, action == Action::"list_threads", resource);

@id("mint_thread_token:agents")
permit (principal in Role::"agents", action == Action::"mint_thread_token", resource);

@id("retry_thread:authenticated")
permit (principal is User, action == Action::"retry_thread", resource);

@id("revoke_device:authenticated")
permit (principal is User, action == Action::"revoke_device", resource);

@id("rollback_thread:authenticated")
permit (principal is User, action == Action::"rollback_thread", resource);

@id("send_message:authenticated")
permit (principal is User, action == Action::"send_message", resource);

@id("start_device_login:public")
permit (principal, action == Action::"start_device_login", resource);

@id("steer_thread:authenticated")
permit (principal is User, action == Action::"steer_thread", resource);

@id("take_over_thread:authenticated")
permit (principal is User, action == Action::"take_over_thread", resource);

@id("thread_entries:authenticated")
permit (principal is User, action == Action::"thread_entries", resource);

@id("thread_events:authenticated")
permit (principal is User, action == Action::"thread_events", resource);

@id("version:public")
permit (principal, action == Action::"version", resource);

@id("whoami:public")
permit (principal, action == Action::"whoami", resource);
