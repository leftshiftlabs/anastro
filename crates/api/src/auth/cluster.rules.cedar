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
    Action::"approve_web_login",
    Action::"link_inference_account",
    Action::"reauth_inference_account",
    Action::"connect_onepassword",
    Action::"delete_project",
    Action::"remove_passkey",
    Action::"unlink_oidc_identity",
    Action::"create_invite",
    Action::"create_recovery_link"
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
