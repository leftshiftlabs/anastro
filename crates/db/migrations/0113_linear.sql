-- Linear (docs/board-automation.md §10.2): an org's Linear workspaces,
-- connected through its own Linear app, and the teams each project uses.
create table integrations.linear_workspaces (
    id               uuid        primary key,
    org_id           uuid        not null references auth.orgs (id) on delete cascade,
    -- Linear's organization ID.
    linear_id        text        not null,
    name             text        not null,
    url_key          text        not null,
    client_id        text        not null,
    -- {client_secret, access_token, webhook_secret}, sealed with `integrations/kek`.
    wrapped_dek      bytea       not null,
    ciphertext       bytea       not null,
    token_expires_at timestamptz,
    -- `registered` (by the app, with `admin`), `manual` (its secret pasted),
    -- or `none` (polled only).
    webhook          text        not null default 'none' check (webhook in ('registered', 'manual', 'none')),
    webhook_id       text,
    connected_by     uuid        references auth.users (id) on delete set null,
    connected_at     timestamptz not null default now(),
    unique (org_id, linear_id)
);

create table integrations.project_linear_teams (
    project_id   uuid        not null references auth.projects (id) on delete cascade,
    workspace_id uuid        not null references integrations.linear_workspaces (id) on delete cascade,
    team_id      text        not null,
    key          text        not null,
    name         text        not null,
    added_by     uuid        references auth.users (id) on delete set null,
    added_at     timestamptz not null default now(),
    primary key (project_id, team_id)
);

-- A column's Linear state per team: {team ID: state ID}. A Linear card
-- entering the column moves its issue there.
alter table boards.columns
    add column linear_states jsonb not null default '{}';
