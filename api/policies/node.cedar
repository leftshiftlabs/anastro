// Generated from the x-roles in api/openapi/node.json by `cargo xtask codegen`. Do not edit.

@id("apply_config:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"apply_config", resource);

@id("backup_now:cluster:operator")
permit (principal in Role::"cluster:operator", action == Action::"backup_now", resource);

@id("backup_status:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"backup_status", resource);

@id("backup_verify:cluster:operator")
permit (principal in Role::"cluster:operator", action == Action::"backup_verify", resource);

@id("config_diff:cluster:operator")
permit (principal in Role::"cluster:operator", action == Action::"config_diff", resource);

@id("etcd_members:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"etcd_members", resource);

@id("etcd_remove_member:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"etcd_remove_member", resource);

@id("get_config:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"get_config", resource);

@id("list_services:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"list_services", resource);

@id("migrate_store:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"migrate_store", resource);

@id("node_benchmark:cluster:operator")
permit (principal in Role::"cluster:operator", action == Action::"node_benchmark", resource);

@id("node_hardware:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"node_hardware", resource);

@id("node_health:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"node_health", resource);

@id("node_liveness:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"node_liveness", resource);

@id("node_version:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"node_version", resource);

@id("pg_upgrade_abort:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"pg_upgrade_abort", resource);

@id("pg_upgrade_cutover:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"pg_upgrade_cutover", resource);

@id("pg_upgrade_finish:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"pg_upgrade_finish", resource);

@id("pg_upgrade_plan:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"pg_upgrade_plan", resource);

@id("pg_upgrade_rollback:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"pg_upgrade_rollback", resource);

@id("pg_upgrade_start:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"pg_upgrade_start", resource);

@id("pg_upgrade_status:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"pg_upgrade_status", resource);

@id("pg_upgrade_step:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"pg_upgrade_step", resource);

@id("postgres_status:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"postgres_status", resource);

@id("postgres_switchover:cluster:operator")
permit (principal in Role::"cluster:operator", action == Action::"postgres_switchover", resource);

@id("put_bootstrap_admin:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"put_bootstrap_admin", resource);

@id("put_secrets:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"put_secrets", resource);

@id("reset:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"reset", resource);

@id("restart_service:cluster:operator")
permit (principal in Role::"cluster:operator", action == Action::"restart_service", resource);

@id("restore:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"restore", resource);

@id("restore_hold:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"restore_hold", resource);

@id("restore_release:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"restore_release", resource);

@id("secrets_status:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"secrets_status", resource);

@id("service_logs:cluster:operator")
permit (principal in Role::"cluster:operator", action == Action::"service_logs", resource);

@id("test_store:cluster:operator")
permit (principal in Role::"cluster:operator", action == Action::"test_store", resource);

@id("upgrade:cluster:admin")
permit (principal in Role::"cluster:admin", action == Action::"upgrade", resource);
