// A service account's tokens can't mint more of its tokens: every token is
// narrower than what it came from, and one that renewed itself would never
// expire (§18.4).
@id("service-accounts-mint-no-tokens")
forbid (
  principal is ServiceAccount,
  action == Action::"create_service_account_token",
  resource
);

// Sensitive actions need a recent strong sign-in (§18.2): a device key, which
// proves itself on every request, or a passkey or OIDC sign-in within
// `[auth] step_up`. A web session signed in by a device's code re-authenticates.
@id("sensitive-actions-need-fresh-auth")
forbid (
  principal is User,
  action in [
    Action::"approve_device_login",
    Action::"enroll_device",
    Action::"approve_web_login",
    Action::"link_inference_account",
    Action::"reauth_inference_account",
    Action::"connect_onepassword",
    Action::"remove_github_app",
    Action::"delete_project",
    Action::"remove_host",
    Action::"admit_host",
    Action::"remove_passkey",
    Action::"unlink_oidc_identity",
    Action::"create_invite",
    Action::"create_recovery_link",
    Action::"fs_org_shred",
    Action::"reveal_cluster_secret"
  ],
  resource
)
unless {
  ["device_key", "passkey", "oidc"].contains(context.auth_method) &&
  context.auth_age_seconds < context.step_up_seconds
};

// A new credential needs a recent sign-in of any kind, so a user signed in by
// a device's code can add their first passkey.
@id("new-credentials-need-fresh-auth")
forbid (
  principal is User,
  action in [Action::"start_passkey_registration", Action::"start_oidc_link"],
  resource
)
unless { context.auth_age_seconds < context.step_up_seconds };

// An API token makes no credentials, more tokens included: each is narrower
// than what it came from (§18.4), and one that renewed itself would never
// expire. Nor is it a fresh sign-in for the sensitive actions above. Neither
// is a tool call through `/mcp`, whatever device it came from.
@id("api-tokens-make-no-credentials")
forbid (
  principal,
  action in [
    Action::"create_api_token",
    Action::"enroll_device",
    Action::"replace_device",
    Action::"create_service_account_api_token",
    Action::"create_service_account_token",
    Action::"start_passkey_registration",
    Action::"finish_passkey_registration",
    Action::"start_passkey_reauth",
    Action::"finish_passkey_reauth",
    Action::"start_oidc_link",
    Action::"start_oidc_reauth"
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
