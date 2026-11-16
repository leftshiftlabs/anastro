-- Browsers reach Anastro only through a device's local UI proxy now (§18.2):
-- no cookie sessions, web logins, passkeys, OIDC or Cloudflare Access.
alter table integrations.mcp_oauth_states drop column binding_hash;
drop table auth.oidc_handoffs;
drop table auth.oidc_role_grants;
drop table auth.oidc_logins;
drop table auth.oidc_identities;
drop table auth.webauthn_challenges;
drop table auth.passkeys;
drop table auth.web_logins;
drop table auth.web_sessions;
