-- Inbound MCP OAuth. No bearer secret or authorization code is stored in clear.
create table auth.mcp_clients (
    id text primary key,
    name text not null,
    redirects text[] not null,
    created_at timestamptz not null default now()
);
create table auth.mcp_authorizations (
    id uuid primary key,
    client_id text not null references auth.mcp_clients(id) on delete cascade,
    redirect_uri text not null,
    state text,
    challenge text not null,
    resource text not null,
    scopes text[] not null,
    expires_at timestamptz not null
);
create table auth.mcp_codes (
    hash bytea primary key,
    client_id text not null references auth.mcp_clients(id) on delete cascade,
    redirect_uri text not null,
    challenge text not null,
    resource text not null,
    user_id uuid not null references auth.users(id) on delete cascade,
    projects uuid[] not null,
    scopes text[] not null,
    expires_at timestamptz not null
);
-- These API tokens can only enter through /mcp, then the ordinary API gate.
create table auth.mcp_access_tokens (
    token_id uuid primary key references auth.api_tokens(id) on delete cascade,
    client_id text not null references auth.mcp_clients(id) on delete cascade,
    resource text not null
);
