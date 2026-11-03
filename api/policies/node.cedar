// Generated from the x-roles in api/openapi/node.json by `cargo xtask codegen`. Do not edit.

@id("list_services:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"list_services", resource);

@id("node_health:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"node_health", resource);

@id("node_version:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"node_version", resource);

@id("postgres_status:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"postgres_status", resource);

@id("postgres_switchover:cluster:operator")
permit (principal in Role::"cluster:operator", action == Action::"postgres_switchover", resource);

@id("restart_service:cluster:operator")
permit (principal in Role::"cluster:operator", action == Action::"restart_service", resource);

@id("service_logs:cluster:operator")
permit (principal in Role::"cluster:operator", action == Action::"service_logs", resource);
