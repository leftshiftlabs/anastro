-- Users, devices and node identities (§18.1–18.3, §11.4).
-- Endpoint IDs are iroh public keys in their canonical text form.

create schema if not exists auth;

create table auth.users (
    id           uuid        primary key,
    name         text        not null unique,
    cluster_role text        check (cluster_role in ('cluster:admin', 'cluster:operator', 'cluster:viewer')),
    disabled_at  timestamptz,
    created_at   timestamptz not null default now()
);

-- A device key is a credential: it authenticates as its user (§18.2).
create table auth.devices (
    endpoint_id text        primary key,
    user_id     uuid        not null references auth.users (id) on delete cascade,
    name        text        not null,
    approved_at timestamptz not null default now(),
    expires_at  timestamptz,
    revoked_at  timestamptz
);

create index devices_user_idx on auth.devices (user_id);

-- Control-plane nodes register their own endpoint on start (machine principal `node`).
create table auth.nodes (
    name          text        primary key,
    endpoint_id   text        not null unique,
    registered_at timestamptz not null default now()
);

-- Pending device logins (§18.3). `id` is the device's polling handle, `code` is what
-- the user types to approve it.
create table auth.device_logins (
    id          uuid        primary key,
    code        text        not null unique,
    endpoint_id text        not null,
    name        text        not null,
    created_at  timestamptz not null default now(),
    expires_at  timestamptz not null,
    approved_by uuid        references auth.users (id) on delete cascade,
    approved_at timestamptz
);
