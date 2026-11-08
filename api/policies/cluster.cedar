// Generated from the x-roles in api/openapi/cluster.json by `cargo xtask codegen`. Do not edit.

@id("approve_device_login:authenticated")
permit (principal is User, action == Action::"approve_device_login", resource);

@id("attach_machine:authenticated")
permit (principal is User, action == Action::"attach_machine", resource);

@id("bash:authenticated")
permit (principal is User, action == Action::"bash", resource);

@id("cordon_host:cluster:operator")
permit (principal in Role::"cluster:operator", action == Action::"cordon_host", resource);

@id("create_machine:authenticated")
permit (principal is User, action == Action::"create_machine", resource);

@id("destroy_machine:authenticated")
permit (principal is User, action == Action::"destroy_machine", resource);

@id("detach_machine:authenticated")
permit (principal is User, action == Action::"detach_machine", resource);

@id("device_login_status:public")
permit (principal, action == Action::"device_login_status", resource);

@id("get_host:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"get_host", resource);

@id("get_machine:authenticated")
permit (principal is User, action == Action::"get_machine", resource);

@id("health:public")
permit (principal, action == Action::"health", resource);

@id("list_devices:authenticated")
permit (principal is User, action == Action::"list_devices", resource);

@id("list_hosts:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"list_hosts", resource);

@id("list_machines:authenticated")
permit (principal is User, action == Action::"list_machines", resource);

@id("list_nodes:cluster:viewer")
permit (principal in Role::"cluster:viewer", action == Action::"list_nodes", resource);

@id("machine_terminal:authenticated")
permit (principal is User, action == Action::"machine_terminal", resource);

@id("resume_machine:authenticated")
permit (principal is User, action == Action::"resume_machine", resource);

@id("revoke_device:authenticated")
permit (principal is User, action == Action::"revoke_device", resource);

@id("signal_machine:authenticated")
permit (principal is User, action == Action::"signal_machine", resource);

@id("spin_down_machine:authenticated")
permit (principal is User, action == Action::"spin_down_machine", resource);

@id("start_device_login:public")
permit (principal, action == Action::"start_device_login", resource);

@id("uncordon_host:cluster:operator")
permit (principal in Role::"cluster:operator", action == Action::"uncordon_host", resource);

@id("version:public")
permit (principal, action == Action::"version", resource);

@id("whoami:public")
permit (principal, action == Action::"whoami", resource);
