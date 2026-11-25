-- Control-plane nodes whose release reads org-sealed integration values
-- (§18.8), and the newest format it reads. `apid` records its node once the
-- node's boot is blessed, so an automatic rollback can't follow; values are
-- sealed per org only once every node in `auth.nodes` has. A reinstalled
-- node (a new endpoint) records again.
create table integrations.seal_readers (
    node        text        primary key references auth.nodes (name) on delete cascade,
    format      integer     not null check (format > 0),
    recorded_at timestamptz not null default now()
);
