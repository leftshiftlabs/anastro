-- Service accounts and their tokens (§18.1, §18.4), and a personal org for every
-- user that predates them (§18.8).

-- A service account belongs to an org, or to one project in it. Its role is
-- an org role (owner, admin, member, viewer) when it belongs to the org, a
-- project role (owner, editor, viewer) when it belongs to a project.
create table auth.service_accounts (
    id             uuid        primary key,
    org_id         uuid        not null references auth.orgs (id) on delete cascade,
    project_id     uuid        references auth.projects (id) on delete cascade,
    name           text        not null,
    role           text        not null,
    created_by     uuid        references auth.users (id) on delete set null,
    created_at     timestamptz not null default now(),
    disabled_at    timestamptz,
    -- Tokens issued before this are rejected (§18.4).
    revoked_before timestamptz,
    check (
        (project_id is null and role in ('owner', 'admin', 'member', 'viewer'))
        or (project_id is not null and role in ('owner', 'editor', 'viewer'))
    )
);

create unique index service_accounts_org_name_idx on auth.service_accounts (org_id, name)
    where project_id is null;
create unique index service_accounts_project_name_idx on auth.service_accounts (project_id, name)
    where project_id is not null;

-- Short-lived bearer tokens, stored as SHA-256 hashes: shown once, never kept.
create table auth.service_account_tokens (
    hash               text        primary key,
    service_account_id uuid        not null references auth.service_accounts (id) on delete cascade,
    created_by         uuid        references auth.users (id) on delete set null,
    issued_at          timestamptz not null default now(),
    expires_at         timestamptz not null
);

create index service_account_tokens_sa_idx on auth.service_account_tokens (service_account_id);

-- Users created before personal orgs existed get one now.
do $$
declare
    u record;
    slug text;
    org uuid;
begin
    for u in select id, name from auth.users
             where not exists (select 1 from auth.orgs o where o.personal_of = auth.users.id)
    loop
        slug := trim(both '-' from lower(regexp_replace(u.name, '[^a-zA-Z0-9]+', '-', 'g')));
        if slug = '' then
            slug := 'user';
        end if;
        slug := left(slug, 32);
        if exists (select 1 from auth.orgs where name = slug) then
            slug := slug || '-' || left(replace(u.id::text, '-', ''), 6);
        end if;
        org := gen_random_uuid();
        insert into auth.orgs (id, name, personal_of) values (org, slug, u.id);
        insert into auth.org_members (org_id, user_id, role) values (org, u.id, 'owner');
    end loop;
end $$;
