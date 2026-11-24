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
