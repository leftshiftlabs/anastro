-- GitHub webhooks already handled (§19.1), by the SHA-256 of their event name
-- and body. The signature covers the body but not when it was sent, so one
-- seen again is ignored.
create table integrations.github_deliveries (
    body_hash bytea primary key check (octet_length(body_hash) = 32),
    received_at timestamptz not null default now()
);
create index github_deliveries_received_at on integrations.github_deliveries (received_at);
