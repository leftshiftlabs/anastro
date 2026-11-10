-- Remote MCP servers (§19.9): the org's servers, OAuth clients apid
-- registered with their authorization servers, users' connections, and the
-- one-time states of authorizations in progress.
--
-- Sealed columns (`wrapped_dek`, `ciphertext`) are envelope-encrypted by apid
-- with `integrations/kek` (§8.2), each under a context naming its row.

create table integrations.mcp_servers (
    id            uuid        primary key,
    org_id        uuid        not null references auth.orgs (id) on delete cascade,
    name          text        not null check (name ~ '^[a-z0-9]([a-z0-9-]{0,30}[a-z0-9])?$'),
    url           text        not null,
    auth          text        not null check (auth in ('none', 'header', 'oauth')),
    -- Empty: every project in the org.
    projects      uuid[]      not null default '{}',
    -- {header?: {name, value}, client_id?, client_secret?}.
    wrapped_dek   bytea       not null,
    ciphertext    bytea       not null,
    -- What the probe found: {server_name?, server_version?, resource_metadata?, scope?}.
    probe         jsonb       not null default '{}'::jsonb,
    created_by    uuid        references auth.users (id) on delete set null,
    created_at    timestamptz not null default now(),
    unique (org_id, name)
);

-- Clients apid registered (RFC 7591), one per server and redirect URI.
create table integrations.mcp_oauth_clients (
    server_id     uuid        not null references integrations.mcp_servers (id) on delete cascade,
    redirect_uri  text        not null,
    issuer        text        not null,
    -- {client_id, client_secret?, auth_method}.
    wrapped_dek   bytea       not null,
    ciphertext    bytea       not null,
    created_at    timestamptz not null default now(),
    primary key (server_id, redirect_uri)
);

-- A user's connection to an OAuth server: their tokens, and what refreshing
-- them takes.
create table integrations.mcp_connections (
    server_id     uuid        not null references integrations.mcp_servers (id) on delete cascade,
    user_id       uuid        not null references auth.users (id) on delete cascade,
    status        text        not null check (status in ('connected', 'needs_auth')),
    status_detail text,
    -- {access_token, refresh_token?, token_endpoint, client_id, client_secret?, auth_method, resource}.
    wrapped_dek   bytea       not null,
    ciphertext    bytea       not null,
    expires_at    timestamptz,
    scope         text,
    connected_at  timestamptz not null default now(),
    updated_at    timestamptz not null default now(),
    primary key (server_id, user_id)
);

-- Authorizations in progress. Stored hashed; single-use.
create table integrations.mcp_oauth_states (
    state_hash    bytea       primary key,
    server_id     uuid        not null references integrations.mcp_servers (id) on delete cascade,
    user_id       uuid        not null references auth.users (id) on delete cascade,
    -- The browser's binding cookie, hashed, when a browser started it.
    binding_hash  bytea,
    return_to     text,
    -- {verifier, redirect_uri, token_endpoint, client_id, client_secret?, auth_method, resource}.
    wrapped_dek   bytea       not null,
    ciphertext    bytea       not null,
    expires_at    timestamptz not null
);
