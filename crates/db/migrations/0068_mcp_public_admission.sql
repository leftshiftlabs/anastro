-- Bound admission to public MCP OAuth flows using transport-derived source digests.
create table auth.mcp_public_admission (
    source_hash bytea not null check (octet_length(source_hash) = 32),
    flow text not null,
    attempts integer not null,
    expires_at timestamptz not null,
    primary key (source_hash, flow)
);
