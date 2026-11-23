alter table inference.accounts drop constraint accounts_kind_check;
alter table inference.accounts add constraint accounts_kind_check
    check (kind in ('codex-oauth', 'openai-api-key', 'anthropic-api-key', 'claude-code', 'antigravity'));

-- Antigravity sign-ins (§17.2): the Google link the agents sidecar's `agy --login` printed, and the
-- code from Antigravity's page, written by whichever node the user reaches and taken (then cleared)
-- by the node whose sidecar holds the login. The code is useless without that process's PKCE verifier.
alter table inference.logins add column verification_uri text;
alter table inference.logins add column code text;
