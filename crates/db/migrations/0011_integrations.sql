-- Org integrations (§19): the cluster's GitHub App, installations and the
-- repositories projects use, git settings, 1Password connections, secret
-- bindings, approvals and agents' saves.
--
-- Sealed columns (`wrapped_dek`, `ciphertext`) are envelope-encrypted by apid
-- with `integrations/kek` (§8.2). 1Password service account tokens are sealed
-- by opd with its own key (`onepassword/kek`), so apid can't open them.

create schema if not exists integrations;

-- The cluster's one GitHub App (§19.1).
create table integrations.github_app (
    singleton      boolean     primary key default true check (singleton),
    app_id         bigint      not null,
    slug           text        not null,
    name           text        not null,
    owner          text,
    client_id      text,
    html_url       text        not null,
    -- `<slug>[bot]`'s user ID, for the bot's no-reply email.
    bot_user_id    bigint,
    -- {private_key, client_secret, webhook_secret}.
    wrapped_dek    bytea       not null,
    ciphertext     bytea       not null,
    created_by     uuid        references auth.users (id) on delete set null,
    created_at     timestamptz not null default now()
);

-- One-time states of the GitHub flows a user starts: creating the app from a
-- manifest, installing it for an org, linking their account. Stored hashed.
create table integrations.github_states (
    state_hash  bytea       primary key,
    purpose     text        not null check (purpose in ('app', 'install', 'user')),
    user_id     uuid        not null references auth.users (id) on delete cascade,
    org_id      uuid        references auth.orgs (id) on delete cascade,
    created_at  timestamptz not null default now(),
    expires_at  timestamptz not null
);

-- The app's installations on GitHub accounts, each the git access of at most
-- one org (§19.1).
create table integrations.github_installations (
    id                   bigint      primary key,
    org_id               uuid        references auth.orgs (id) on delete set null,
    account_login        text        not null,
    account_type         text        not null,
    repository_selection text        not null default 'selected',
    permissions          jsonb       not null default '{}'::jsonb,
    suspended_at         timestamptz,
    removed_at           timestamptz,
    linked_by            uuid        references auth.users (id) on delete set null,
    linked_at            timestamptz,
    updated_at           timestamptz not null default now()
);

create index github_installations_org_idx on integrations.github_installations (org_id)
    where org_id is not null;

-- Repositories a project uses, from its org's installations.
create table integrations.project_repos (
    project_id      uuid        not null references auth.projects (id) on delete cascade,
    -- `owner/name`, lowercase.
    repo            text        not null,
    installation_id bigint      not null references integrations.github_installations (id) on delete cascade,
    write           boolean     not null default false,
    added_by        uuid        references auth.users (id) on delete set null,
    added_at        timestamptz not null default now(),
    primary key (project_id, repo)
);

-- Users' linked GitHub accounts, through the app's user authorization.
create table integrations.github_users (
    user_id     uuid        primary key references auth.users (id) on delete cascade,
    github_id   bigint      not null unique,
    login       text        not null,
    name        text,
    -- The account's no-reply address.
    email       text        not null,
    -- The user-to-server token: {access_token, refresh_token, expires_at}.
    wrapped_dek bytea       not null,
    ciphertext  bytea       not null,
    linked_at   timestamptz not null default now()
);

-- Each org's git identity and branch policy (§19.2); defaults without a row.
create table integrations.git_settings (
    org_id        uuid        primary key references auth.orgs (id) on delete cascade,
    author        text        not null default 'user' check (author in ('user', 'bot', 'fixed')),
    author_name   text,
    author_email  text,
    committer     text        not null default 'bot' check (committer in ('bot', 'author')),
    trailers      text[]      not null default '{}',
    branch_prefix text        not null default 'anastro/',
    signing       text        not null default 'verified' check (signing in ('verified', 'unsigned')),
    updated_by    uuid        references auth.users (id) on delete set null,
    updated_at    timestamptz not null default now(),
    check (author <> 'fixed' or (author_name is not null and author_email is not null))
);

-- Installation tokens minted for machines (§19.3), kept until they expire so
-- that removing access revokes them on GitHub too.
create table integrations.git_tokens (
    id              uuid        primary key,
    machine_id      uuid        not null references machines.machines (id) on delete cascade,
    project_id      uuid        not null references auth.projects (id) on delete cascade,
    acting_as       uuid        not null,
    repo            text        not null,
    write           boolean     not null,
    installation_id bigint      not null,
    wrapped_dek     bytea       not null,
    ciphertext      bytea       not null,
    expires_at      timestamptz not null,
    created_at      timestamptz not null default now(),
    revoked_at      timestamptz
);

create index git_tokens_live_idx on integrations.git_tokens (expires_at) where revoked_at is null;

-- 1Password service accounts connected to an org (§19.4). A personal
-- connection serves only its user's threads and machines.
create table integrations.op_connections (
    id            uuid        primary key,
    org_id        uuid        not null references auth.orgs (id) on delete cascade,
    user_id       uuid        references auth.users (id) on delete cascade,
    label         text        not null,
    -- The token, sealed by opd.
    sealed        text        not null,
    -- [{id, name, enabled}] as the token saw them when connected.
    vaults        jsonb       not null default '[]'::jsonb,
    -- The vault agents save to (§19.7), by ID; must be enabled.
    write_vault   text,
    status        text        not null default 'active' check (status in ('active', 'broken')),
    status_detail text,
    expires_at    timestamptz,
    created_by    uuid        references auth.users (id) on delete set null,
    created_at    timestamptz not null default now(),
    updated_at    timestamptz not null default now()
);

create index op_connections_org_idx on integrations.op_connections (org_id);

-- Where each secret a project's code declares comes from (§19.5).
create table integrations.secret_bindings (
    project_id       uuid        not null references auth.projects (id) on delete cascade,
    name             text        not null,
    connection_id    uuid        not null references integrations.op_connections (id) on delete cascade,
    -- op://vault/item[/section]/field
    reference        text        not null,
    approval         text        not null default 'none'
                                 check (approval in ('none', 'first-use', 'every-use')),
    -- Bound to an item Anastro created (§19.7): only those may be replaced.
    created_item     boolean     not null default false,
    created_by       uuid,
    created_at       timestamptz not null default now(),
    updated_at       timestamptz not null default now(),
    last_resolved_at timestamptz,
    primary key (project_id, name)
);

-- Names machines declared that the project hasn't bound (§19.5).
create table integrations.secret_needs (
    project_id  uuid        not null references auth.projects (id) on delete cascade,
    name        text        not null,
    machine_id  uuid,
    first_seen  timestamptz not null default now(),
    last_seen   timestamptz not null default now(),
    primary key (project_id, name)
);

-- Approvals of a binding for a machine (§19.5): `first-use` once per machine,
-- `every-use` once per boot.
create table integrations.secret_approvals (
    id          uuid        primary key,
    project_id  uuid        not null references auth.projects (id) on delete cascade,
    name        text        not null,
    machine_id  uuid        not null references machines.machines (id) on delete cascade,
    -- The machine's boot it's for, under `every-use`.
    boot        uuid,
    status      text        not null default 'pending' check (status in ('pending', 'approved', 'denied')),
    decided_by  uuid        references auth.users (id) on delete set null,
    decided_at  timestamptz,
    created_at  timestamptz not null default now()
);

create unique index secret_approvals_one_idx on integrations.secret_approvals
    (project_id, name, machine_id, coalesce(boot, '00000000-0000-0000-0000-000000000000'::uuid));

-- Per-project secret settings (§19.7); defaults without a row.
create table integrations.project_secret_settings (
    project_id    uuid        primary key references auth.projects (id) on delete cascade,
    allow_save    boolean     not null default true,
    save_approval text        not null default 'always' check (save_approval in ('always', 'none')),
    updated_at    timestamptz not null default now()
);

-- Secrets agents saved (§19.7), queued until they're written to 1Password.
-- The value is sealed until then, and dropped once written or rejected.
create table integrations.secret_saves (
    id              uuid        primary key,
    project_id      uuid        not null references auth.projects (id) on delete cascade,
    machine_id      uuid        references machines.machines (id) on delete set null,
    thread_id       uuid,
    acting_as       uuid        not null,
    name            text        not null,
    kind            text        not null check (kind in ('api-credential', 'password', 'secure-note', 'document')),
    host            text,
    command         text,
    connection_id   uuid        not null references integrations.op_connections (id) on delete cascade,
    vault           text        not null,
    title           text        not null,
    replace         boolean     not null default false,
    bind            boolean     not null default false,
    wrapped_dek     bytea,
    ciphertext      bytea,
    status          text        not null default 'pending_approval'
                                check (status in ('pending_approval', 'queued', 'saved', 'failed', 'rejected')),
    item_id         text,
    reference       text,
    attempts        integer     not null default 0,
    next_attempt_at timestamptz not null default now(),
    error           text,
    decided_by      uuid        references auth.users (id) on delete set null,
    created_at      timestamptz not null default now(),
    saved_at        timestamptz
);

create index secret_saves_queue_idx on integrations.secret_saves (next_attempt_at) where status = 'queued';
create index secret_saves_project_idx on integrations.secret_saves (project_id, created_at);
