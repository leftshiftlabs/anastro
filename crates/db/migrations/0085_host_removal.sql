-- Removing a worker revokes its enrollment even while old signed configs exist.
create table machines.removed_hosts (
    node text primary key,
    endpoint_id text not null unique,
    removed_at timestamptz not null default now(),
    removed_by text not null
);

-- Serialize removal against new grants and leases, including lease renewals.
-- The table lock is shared by ordinary writers and exclusive during removal.
create function machines.check_runner_enrollment() returns trigger language plpgsql as $$
begin
    perform 1 from machines.removed_hosts where endpoint_id = new.runner;
    if found and (tg_op = 'INSERT' or new.runner <> old.runner or new.expires_at > old.expires_at) then
        raise exception 'runner enrollment has been revoked' using errcode = '23514';
    end if;
    return new;
end;
$$;
create trigger runner_enrollment before insert or update on dwfs.grants
    for each row execute function machines.check_runner_enrollment();
create trigger runner_enrollment before insert or update on dwfs.leases
    for each row execute function machines.check_runner_enrollment();
