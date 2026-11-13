-- A durable fence keeps a revoked user's work stopped across sidecar failover.
alter table threads.threads add column access_revoked_at timestamptz;

create function threads.pause_revoked_access() returns trigger language plpgsql as $$
declare paused_thread record; affected uuid;
 old_row jsonb := to_jsonb(old);
begin
    affected := coalesce(old_row->>'user_id', old_row->>'id')::uuid;
    for paused_thread in
        update threads.threads t set access_revoked_at = clock_timestamp()
        from auth.projects p
        where p.id = t.project_id and t.archived_at is null and t.access_revoked_at is null and t.acting_as = affected
          and (tg_table_name = 'users'
            or (tg_table_name = 'project_members' and t.project_id = (old_row->>'project_id')::uuid)
            or (tg_table_name = 'org_members' and p.org_id = (old_row->>'org_id')::uuid))
          and (not exists (
            select from auth.users u left join auth.org_members om on om.user_id = u.id and om.org_id = p.org_id
            left join auth.project_members pm on pm.user_id = u.id and pm.project_id = p.id
            where u.id = t.acting_as and u.disabled_at is null
              and (om.role in ('owner', 'admin') or pm.role in ('owner', 'editor')))
            or (tg_table_name = 'org_members' and not exists(select from auth.org_members om where om.org_id=p.org_id and om.user_id=affected)))
        returning t.id
    loop
        delete from threads.tokens where thread_id = paused_thread.id;
        insert into inference.revocations (subject, revoked_before) values ('thread:' || paused_thread.id, clock_timestamp())
        on conflict (subject) do update set revoked_before = excluded.revoked_before;
        insert into inference.revocations (subject, revoked_before)
        select 'machine:' || m.id, clock_timestamp() from machines.machines m where m.thread_id = paused_thread.id
        on conflict (subject) do update set revoked_before = excluded.revoked_before;
        insert into core.events (type, subject, payload) values ('thread.access_revoked', 'thread:' || paused_thread.id, '{}'::jsonb);
    end loop;
    perform pg_notify('anastro_agents', 'access');
    return null;
end $$;

create trigger pause_threads_user after update of disabled_at on auth.users
    for each row execute function threads.pause_revoked_access();
create trigger pause_threads_org_member after delete or update on auth.org_members
    for each row execute function threads.pause_revoked_access();
create trigger pause_threads_project_member after delete or update on auth.project_members
    for each row execute function threads.pause_revoked_access();
