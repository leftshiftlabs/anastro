-- The tunnel's redirect store (§11.5). A flow started over iroh names its
-- client; the provider's redirect lands on the hooks hostname, which keeps
-- its parameters under the state's SHA-256 and sends the browser back to the
-- client kind recorded here, never one the URL names. The client that started
-- the flow then claims them over iroh with a secret only it holds.
create table integrations.redirects (
    state_hash bytea primary key check (octet_length(state_hash) = 32),
    flow text not null check (flow in ('github', 'connector')),
    client text not null check (client in ('cli', 'desktop', 'ios')),
    user_id uuid not null references auth.users(id) on delete cascade,
    claim_hash bytea not null check (octet_length(claim_hash) = 32),
    params jsonb,
    expires_at timestamptz not null
);
create index redirects_expires_at on integrations.redirects (expires_at);
