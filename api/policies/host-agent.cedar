// Generated from the x-roles in api/openapi/host-agent.json by `cargo xtask codegen`. Do not edit.

@id("agent_git_commit:agent")
permit (principal in Role::"agent", action == Action::"agent_git_commit", resource);

@id("agent_git_credential:agent")
permit (principal in Role::"agent", action == Action::"agent_git_credential", resource);

@id("agent_git_push:agent")
permit (principal in Role::"agent", action == Action::"agent_git_push", resource);

@id("agent_git_refs:agent")
permit (principal in Role::"agent", action == Action::"agent_git_refs", resource);

@id("agent_github_delete:agent")
permit (principal in Role::"agent", action == Action::"agent_github_delete", resource);

@id("agent_github_get:agent")
permit (principal in Role::"agent", action == Action::"agent_github_get", resource);

@id("agent_github_patch:agent")
permit (principal in Role::"agent", action == Action::"agent_github_patch", resource);

@id("agent_github_post:agent")
permit (principal in Role::"agent", action == Action::"agent_github_post", resource);

@id("agent_github_put:agent")
permit (principal in Role::"agent", action == Action::"agent_github_put", resource);

@id("agent_heartbeat:agent")
permit (principal in Role::"agent", action == Action::"agent_heartbeat", resource);

@id("agent_inference_get:agent")
permit (principal in Role::"agent", action == Action::"agent_inference_get", resource);

@id("agent_inference_post:agent")
permit (principal in Role::"agent", action == Action::"agent_inference_post", resource);

@id("agent_inference_token:agent")
permit (principal in Role::"agent", action == Action::"agent_inference_token", resource);

@id("agent_machine_secrets:agent")
permit (principal in Role::"agent", action == Action::"agent_machine_secrets", resource);

@id("agent_package_refused:agent")
permit (principal in Role::"agent", action == Action::"agent_package_refused", resource);

@id("agent_register:public")
permit (principal, action == Action::"agent_register", resource);

@id("agent_save_secret:agent")
permit (principal in Role::"agent", action == Action::"agent_save_secret", resource);
