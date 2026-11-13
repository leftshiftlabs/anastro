-- A workstation takes a branch only after the machine has stopped and its writer released it.
create table dwfs.workstation_mounts (
    machine_id uuid primary key references machines.machines(id),
    id uuid not null unique,
    branch_id uuid not null unique references dwfs.branches(id),
    user_id uuid not null references auth.users(id),
    runner text not null,
    expires_at timestamptz not null,
    closed_at timestamptz
);
alter table dwfs.leases add column workstation_mount_id uuid;

-- Lock the same branch as AcquireLease. Even a stale scheduler pass or a restore
-- cannot start a second writer while a workstation reservation is live.
create function dwfs.guard_workstation_mount() returns trigger language plpgsql as $$
begin
    if old.branch_id is not null and
       (new.branch_id is distinct from old.branch_id or new.desired_state is distinct from old.desired_state) then
        perform 1 from dwfs.branches where id = old.branch_id for update;
        if exists(select from dwfs.workstation_mounts where machine_id = old.id and (expires_at > now() or
            (new.branch_id is not distinct from old.branch_id and closed_at is null and
             exists(select from dwfs.leases where workstation_mount_id = dwfs.workstation_mounts.id)))) then
            raise exception 'workspace needs workstation recovery; unmount it first' using errcode = '55000';
        end if;
    end if;
    return new;
end $$;
create trigger guard_workstation_mount before update on machines.machines
    for each row execute function dwfs.guard_workstation_mount();
