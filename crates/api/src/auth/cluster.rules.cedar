// A service account's tokens can't mint more of its tokens: every token is
// narrower than what it came from, and one that renewed itself would never
// expire (§18.4).
@id("service-accounts-mint-no-tokens")
forbid (
  principal is ServiceAccount,
  action == Action::"create_service_account_token",
  resource
);

// Sensitive actions need a person's device key (§18.2), which proves itself on
// every request: not an API token, and not a model calling tools through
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
    Action::"remove_host",
    Action::"admit_host",
    Action::"create_invite",
    Action::"create_recovery_link",
    Action::"fs_org_shred",
    Action::"reveal_cluster_secret"
  ],
  resource
)
unless { context.auth_method == "device_key" };

// An API token makes no credentials, more tokens included: each is narrower
// than what it came from (§18.4), and one that renewed itself would never
// expire. Neither does a tool call through `/mcp`, whatever device it came
// from.
@id("api-tokens-make-no-credentials")
forbid (
  principal,
  action in [
    Action::"create_api_token",
    Action::"enroll_device",
    Action::"replace_device",
    Action::"create_service_account_api_token",
    Action::"create_service_account_token"
  ],
  resource
)
when { ["api_token", "mcp"].contains(context.auth_method) };

// Pins belong to people, and workstation mounts require their enrolled device.
// Reject bearer tokens before extracting the transport's authenticated peer.
@id("api-tokens-manage-no-human-storage")
forbid (
  principal,
  action in [
    Action::"pin_snapshot",
    Action::"unpin_snapshot",
    Action::"list_snapshot_pins",
    Action::"mount_snapshot",
    Action::"takeover_mount",
    Action::"release_workstation_mount",
    Action::"fs_org_shred"
  ],
  resource
)
when { context.auth_method == "api_token" };

// Nor does a service account mint itself API tokens.
@id("service-accounts-mint-no-api-tokens")
forbid (
  principal is ServiceAccount,
  action == Action::"create_service_account_api_token",
  resource
);

// An operator key (§4.4) reaches the cluster API only to drain a node before
// a rollout reboots it, to take it back after, and to rebalance the hosts
// after the last node (§9.6).
@id("operator-keys-only-drain-nodes")
forbid (principal is Operator, action, resource)
unless {
  action in [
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
