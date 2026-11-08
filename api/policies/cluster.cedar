// Generated from the x-roles in api/openapi/cluster.json by `cargo xtask codegen`. Do not edit.

@id("approve_device_login:authenticated")
permit (principal is User, action == Action::"approve_device_login", resource);

@id("device_login_status:public")
permit (principal, action == Action::"device_login_status", resource);

@id("fs_reindex:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"fs_reindex", resource);

@id("fs_status:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"fs_status", resource);

@id("health:public")
permit (principal, action == Action::"health", resource);

@id("list_devices:authenticated")
permit (principal is User, action == Action::"list_devices", resource);

@id("list_nodes:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"list_nodes", resource);

@id("revoke_device:authenticated")
permit (principal is User, action == Action::"revoke_device", resource);

@id("start_device_login:public")
permit (principal, action == Action::"start_device_login", resource);

@id("version:public")
permit (principal, action == Action::"version", resource);

@id("whoami:public")
permit (principal, action == Action::"whoami", resource);
