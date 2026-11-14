-- Durable Garage object accounting. Gateways serialize changes through the
-- per-org row, while one row per object fences upload retries and expired
-- uploaders.

create table dwfs.object_quotas (
    -- Accounting follows immutable object ownership, not the mutable org
    -- catalog row. Deleting an org must not erase charges while Garage still
    -- contains its bytes; reconciliation releases them only after deletion.
    org_id          uuid   primary key,
    quota_bytes     bigint not null check (quota_bytes > 0),
    reserved_bytes  bigint not null default 0 check (reserved_bytes >= 0),
    committed_bytes bigint not null default 0 check (committed_bytes >= 0),
    check (reserved_bytes <= 9223372036854775807 - committed_bytes)
);

create table dwfs.object_accounting (
    object_key       text        primary key,
    org_id           uuid        not null references dwfs.object_quotas (org_id) on delete cascade,
    kind             text        not null check (kind in ('pack', 'snapshot')),
    state            text        not null check (state in ('reserved', 'committed', 'released')),
    size_bytes       bigint      not null check (size_bytes >= 0),
    lease_id         uuid,
    lease_expires_at timestamptz,
    committed_at     timestamptz,
    released_at      timestamptz,
    last_seen_at     timestamptz,
    created_at       timestamptz not null default now(),
    updated_at       timestamptz not null default now(),
    check ((state = 'reserved') = (lease_id is not null)),
    check ((state = 'reserved') = (lease_expires_at is not null)),
    check (state <> 'committed' or committed_at is not null),
    check (state <> 'released' or released_at is not null)
);

create index object_accounting_org_idx on dwfs.object_accounting (org_id);
create index object_accounting_expiry_idx on dwfs.object_accounting (lease_expires_at)
    where state = 'reserved';
