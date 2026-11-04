// Generated from the x-roles in api/openapi/maintenance.json by `cargo xtask codegen`. Do not edit.

@id("maintenance_apply:public")
permit (principal, action == Action::"maintenance_apply", resource);

@id("maintenance_info:public")
permit (principal, action == Action::"maintenance_info", resource);
