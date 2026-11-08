-- Orgs, projects and their members (§18.1, §18.5).

create table auth.orgs (
    id          uuid        primary key,
    name        text        not null unique,
    -- The user whose personal org this is; null for a shared org.
    personal_of uuid        unique references auth.users (id) on delete cascade,
    created_at  timestamptz not null default now()
);

create table auth.org_members (
    org_id     uuid        not null references auth.orgs (id) on delete cascade,
    user_id    uuid        not null references auth.users (id) on delete cascade,
    role       text        not null check (role in ('owner', 'admin', 'member', 'viewer')),
    created_at timestamptz not null default now(),
    primary key (org_id, user_id)
);

create index org_members_user_idx on auth.org_members (user_id);

create table auth.projects (
    id         uuid        primary key,
    org_id     uuid        not null references auth.orgs (id) on delete cascade,
    name       text        not null,
    created_at timestamptz not null default now(),
    unique (org_id, name)
);

create table auth.project_members (
    project_id uuid        not null references auth.projects (id) on delete cascade,
    user_id    uuid        not null references auth.users (id) on delete cascade,
    role       text        not null check (role in ('owner', 'editor', 'viewer')),
    created_at timestamptz not null default now(),
    primary key (project_id, user_id)
);

create index project_members_user_idx on auth.project_members (user_id);
