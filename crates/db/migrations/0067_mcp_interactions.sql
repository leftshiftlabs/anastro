-- Human responses to a remote server request, bound to the acting-as user and call.
create table integrations.mcp_interactions (
    id uuid primary key,
    server_id uuid not null references integrations.mcp_servers(id) on delete cascade,
    thread_id uuid not null references threads.threads(id) on delete cascade,
    user_id uuid not null references auth.users(id) on delete cascade,
    method text not null,
    params jsonb not null,
    result jsonb,
    expires_at timestamptz not null default now()+interval '5 minutes'
);
