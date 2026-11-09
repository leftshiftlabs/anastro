-- API tokens, OIDC sign-ins finished from the UI, invites accepted with
-- OIDC, roles that track the IdP's groups, and Cloudflare Access (§18.2-18.4).

-- Personal and service-account API tokens: `anastro_at_<id><secret>`, shown
-- once. The ID finds the row; only the secret's SHA-256 is here. `projects`
-- (null: wherever the owner reaches) and `scopes` (empty: every operation)
-- narrow it.
create table auth.api_tokens (
    id                 uuid        primary key,
    name               text        not null,
    user_id            uuid        references auth.users (id) on delete cascade,
    service_account_id uuid        references auth.service_accounts (id) on delete cascade,
    secret_hash        bytea       not null,
    projects           uuid[],
    scopes             text[]      not null default '{}',
    created_by         uuid        references auth.users (id) on delete set null,
    created_at         timestamptz not null default now(),
    expires_at         timestamptz not null,
    last_used_at       timestamptz,
    check ((user_id is null) <> (service_account_id is null))
);

create index api_tokens_user_idx on auth.api_tokens (user_id);
create index api_tokens_service_account_idx on auth.api_tokens (service_account_id);

-- A verified OIDC sign-in waits here for the browser's same-origin finish,
-- which can see (and replace) the session it had: the provider's redirect
-- can't carry a `SameSite=Strict` cookie. The browser holds the secret.
create table auth.oidc_handoffs (
    secret_hash bytea       primary key,
    user_id     uuid        not null references auth.users (id) on delete cascade,
    provider    text        not null,
    name        text        not null,
    return_to   text        not null,
    expires_at  timestamptz not null
);

-- An invite accepted by signing in with a provider.
alter table auth.oidc_logins
    drop constraint oidc_logins_purpose_check,
    add constraint oidc_logins_purpose_check
        check (purpose in ('sign_in', 'reauth', 'link', 'enroll')),
    add column enrollment_id uuid references auth.enrollments (id) on delete cascade,
    add column user_name text;

-- Roles a provider's role mappings gave, and what the user had before, so
-- leaving the group takes them back. `scope` is `cluster` or `org:<id>`.
create table auth.oidc_role_grants (
    user_id    uuid        not null references auth.users (id) on delete cascade,
    provider   text        not null,
    scope      text        not null,
    org_id     uuid        references auth.orgs (id) on delete cascade,
    role       text        not null,
    prior_role text,
    granted_at timestamptz not null default now(),
    primary key (user_id, provider, scope)
);

alter table auth.web_sessions
    drop constraint web_sessions_auth_method_check,
    add constraint web_sessions_auth_method_check
        check (auth_method in ('device_code', 'passkey', 'oidc', 'cloudflare_access'));
