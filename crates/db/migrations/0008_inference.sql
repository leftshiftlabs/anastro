-- Inference accounts, their credentials, gateway tokens and usage (§17).

create schema if not exists inference;

-- An account linked to an org (§17.1). Removing one keeps the row, so usage
-- stays attributable, but deletes its credentials.
create table inference.accounts (
    id                 uuid        primary key,
    org_id             uuid        not null references auth.orgs (id) on delete cascade,
    kind               text        not null check (kind in ('codex-oauth', 'openai-api-key', 'anthropic-api-key')),
    label              text        not null,
    status             text        not null default 'active'
                       check (status in ('active', 'needs_reauth', 'limited', 'not_eligible', 'revoked')),
    status_detail      text,
    limited_until      timestamptz,
    -- An OpenAI- or Anthropic-compatible API other than the provider's own.
    base_url           text,
    plan               text,
    provider_account   text,
    email              text,
    limits             jsonb       not null default '{}'::jsonb,
    credential_version bigint      not null default 1,
    is_default         boolean     not null default false,
    daily_token_budget bigint      check (daily_token_budget > 0),
    linked_by          uuid        references auth.users (id) on delete set null,
    linked_at          timestamptz not null default now(),
    last_refresh       timestamptz,
    removed_at         timestamptz
);

create index accounts_org_idx on inference.accounts (org_id) where removed_at is null;
create unique index accounts_default_idx on inference.accounts (org_id)
    where is_default and removed_at is null;

-- Envelope encryption (§8.2): `ciphertext` is the credential under a random
-- data key; `wrapped_dek` is that key under the org's key. Both bind the
-- account and version as associated data.
create table inference.credentials (
    account_id  uuid        primary key references inference.accounts (id) on delete cascade,
    version     bigint      not null,
    wrapped_dek bytea       not null,
    ciphertext  bytea       not null,
    updated_at  timestamptz not null default now()
);

-- Device-code logins (§17.2), for their status across nodes. The device code
-- itself stays in the memory of the node polling for it.
create table inference.logins (
    id          uuid        primary key,
    org_id      uuid        not null references auth.orgs (id) on delete cascade,
    -- Set when re-authenticating an existing account.
    account_id  uuid        references inference.accounts (id) on delete cascade,
    kind        text        not null,
    label       text        not null,
    user_code   text        not null,
    status      text        not null default 'pending'
                check (status in ('pending', 'linked', 'expired', 'failed')),
    detail      text,
    started_by  uuid        references auth.users (id) on delete set null,
    created_at  timestamptz not null default now(),
    expires_at  timestamptz not null
);

-- Personal gateway tokens (`anastroctl inference token`), so they can be
-- listed and revoked. Thread and machine tokens are revoked by subject.
create table inference.tokens (
    id         uuid        primary key,
    user_id    uuid        not null references auth.users (id) on delete cascade,
    org_id     uuid        not null references auth.orgs (id) on delete cascade,
    issued_at  timestamptz not null,
    expires_at timestamptz not null,
    revoked_at timestamptz
);

create index tokens_user_idx on inference.tokens (user_id);

-- Tokens about a subject (`thread:<id>`, `machine:<id>`, `user:<id>`,
-- `project:<id>`) issued before `revoked_before` are refused (§18.4).
create table inference.revocations (
    subject        text        primary key,
    revoked_before timestamptz not null
);

-- One row per gateway request (§17.3, accounting).
create table inference.usage (
    id            uuid        primary key,
    at            timestamptz not null default now(),
    org_id        uuid        not null references auth.orgs (id) on delete cascade,
    account_id    uuid        not null references inference.accounts (id) on delete cascade,
    user_id       uuid        references auth.users (id) on delete set null,
    principal     text        not null,
    project_id    uuid,
    thread_id     uuid,
    machine_id    uuid,
    model         text        not null,
    input_tokens  bigint      not null default 0,
    output_tokens bigint      not null default 0,
    cached_tokens bigint      not null default 0,
    outcome       text        not null check (outcome in ('ok', 'error', 'cut_off', 'cancelled'))
);

create index usage_account_idx on inference.usage (account_id, at);
create index usage_org_idx on inference.usage (org_id, at);
