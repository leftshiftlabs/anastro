// Generated from the x-roles in api/openapi/dwfs.json by `cargo xtask codegen`. Do not edit.

@id("acquire_lease:runner")
permit (principal in Role::"runner", action == Action::"acquire_lease", resource);

@id("adopt_orphan:runner")
permit (principal in Role::"runner", action == Action::"adopt_orphan", resource);

@id("authorize_peer:runner")
permit (principal in Role::"runner", action == Action::"authorize_peer", resource);

@id("commit_snapshot:runner")
permit (principal in Role::"runner", action == Action::"commit_snapshot", resource);

@id("create_branch:runner")
permit (principal in Role::"runner", action == Action::"create_branch", resource);

@id("get_snapshot:runner")
permit (principal in Role::"runner", action == Action::"get_snapshot", resource);

@id("handoff_target:runner")
permit (principal in Role::"runner", action == Action::"handoff_target", resource);

@id("lookup_locations:runner")
permit (principal in Role::"runner", action == Action::"lookup_locations", resource);

@id("mark_portable:runner")
permit (principal in Role::"runner", action == Action::"mark_portable", resource);

@id("peer_routes:runner")
permit (principal in Role::"runner", action == Action::"peer_routes", resource);

@id("pin:runner")
permit (principal in Role::"runner", action == Action::"pin", resource);

@id("presign_puts:runner")
permit (principal in Role::"runner", action == Action::"presign_puts", resource);

@id("put_retain_set:runner")
permit (principal in Role::"runner", action == Action::"put_retain_set", resource);

@id("register_locations:runner")
permit (principal in Role::"runner", action == Action::"register_locations", resource);

@id("release_lease:runner")
permit (principal in Role::"runner", action == Action::"release_lease", resource);

@id("renew_lease:runner")
permit (principal in Role::"runner", action == Action::"renew_lease", resource);

@id("report_provider:runner")
permit (principal in Role::"runner", action == Action::"report_provider", resource);

@id("transfer_lease:runner")
permit (principal in Role::"runner", action == Action::"transfer_lease", resource);

@id("unpin:runner")
permit (principal in Role::"runner", action == Action::"unpin", resource);

@id("usage:runner")
permit (principal in Role::"runner", action == Action::"usage", resource);
