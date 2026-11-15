-- Each node's hardware report (§2.4), as its apid, host agent or objects
-- gateway last published it, and a benchmark asked of it.
create table machines.node_hardware (
    node text primary key,
    report jsonb not null,
    -- The report's health.status, to tell when it changes.
    status text not null,
    reported_at timestamptz not null default now(),
    benchmark_requested_at timestamptz,
    benchmark_force boolean not null default false
);
