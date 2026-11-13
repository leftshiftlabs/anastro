-- A read-only lease is valid only for the generation of the grant that
-- created it. Revocation keeps the grant row as a tombstone so a later grant
-- cannot make an old lease valid again.
alter table dwfs.grants
    add column generation bigint not null default 1 check (generation > 0),
    add column revoked_at timestamptz;

alter table dwfs.leases
    add column grant_generation bigint not null default 0 check (grant_generation >= 0);

-- Existing RO leases predate generation fencing. Conservatively invalidate
-- all of them during the upgrade. Runners with a still-active grant reacquire
-- a lease on their next request; no operator data repair is needed.
update dwfs.leases
set expires_at = least(expires_at, now()),
    released_at = coalesce(released_at, now())
where mode = 'ro' and released_at is null;

-- Keep rolling upgrades safe. An older apid does not provide
-- grant_generation and its renewal statement does not join the grant. The
-- trigger fills the generation on insert and refuses an extension unless the
-- same grant generation is still active. Revocation updates are allowed once
-- they set released_at.
create function dwfs.fence_ro_lease_grant() returns trigger
language plpgsql as $$
declare
    active_generation bigint;
begin
    if new.mode <> 'ro' or new.released_at is not null then
        return new;
    end if;

    select generation into active_generation
    from dwfs.grants
    where workspace_id = new.workspace_id and runner = new.runner
      and revoked_at is null and (expires_at is null or expires_at > now())
    for share;

    if new.grant_generation = 0 then
        new.grant_generation := active_generation;
    end if;
    if active_generation is null or new.grant_generation <> active_generation then
        raise exception 'read-only lease has no matching active grant generation'
            using errcode = '23514';
    end if;
    return new;
end;
$$;

create trigger fence_ro_lease_grant
before insert or update of expires_at, released_at, grant_generation on dwfs.leases
for each row execute function dwfs.fence_ro_lease_grant();

alter table dwfs.leases
    add check (mode = 'rw' or released_at is not null or grant_generation > 0);

create index grants_active_runner_idx
    on dwfs.grants (runner, workspace_id, generation)
    where revoked_at is null;
