-- One node reloads store consumers at a time. A crashed node's claim expires.
create table secrets.consumer_rollout (
    singleton boolean primary key default true check (singleton),
    node text not null,
    expires_at timestamptz not null
);
