-- Machine tokens (§17.4): agents inside a machine call the inference gateway
-- with a token bound to the machine and its acting-as user. A project lets
-- its machines have one (off until an owner turns it on), and only where
-- the cluster's `inference.policy.allow_machine_tokens` does too.
alter table auth.projects
    add column machine_tokens boolean not null default false;

-- A machine's tokens stop working when it spins down or is destroyed, is
-- restored onto another branch, is detached or attached, changes owner, or
-- the thread it's attached to is taken over (§18.4): whatever path makes the
-- change, `revoked_before` on `machine:<id>` moves to it. `clock_timestamp()`,
-- not the transaction's start: a token minted while this transaction waited
-- for the machine's row (apid reads it `for share`) must be revoked too.
create function machines.revoke_machine_tokens() returns trigger language plpgsql as $$
begin
    insert into inference.revocations (subject, revoked_before)
    values ('machine:' || new.id, clock_timestamp())
    on conflict (subject) do update
        set revoked_before = greatest(inference.revocations.revoked_before, excluded.revoked_before);
    return null;
end $$;

create trigger machines_revoke_tokens after update on machines.machines
    for each row
    when (old.thread_id is distinct from new.thread_id
          or old.branch_id is distinct from new.branch_id
          or old.owner_id is distinct from new.owner_id
          or (old.desired_state = 'running' and new.desired_state <> 'running'))
    execute function machines.revoke_machine_tokens();

create function threads.revoke_attached_machine_tokens() returns trigger language plpgsql as $$
begin
    insert into inference.revocations (subject, revoked_before)
    select 'machine:' || m.id, clock_timestamp() from machines.machines m where m.thread_id = new.id
    on conflict (subject) do update
        set revoked_before = greatest(inference.revocations.revoked_before, excluded.revoked_before);
    return null;
end $$;

create trigger threads_revoke_machine_tokens after update on threads.threads
    for each row
    when (old.acting_as is distinct from new.acting_as)
    execute function threads.revoke_attached_machine_tokens();
