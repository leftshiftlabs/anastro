-- Keep disconnects effective even when an OAuth callback or header probe is in flight.
create table integrations.mcp_connection_epochs (
    server_id uuid not null references integrations.mcp_servers(id) on delete cascade,
    user_id uuid not null references auth.users(id) on delete cascade,
    epoch bigint not null default 0,
    primary key (server_id, user_id)
);
