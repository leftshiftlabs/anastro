-- Explicit Kandev-style column events. Null preserves existing step behavior.
alter table boards.columns add column events jsonb;
alter table boards.cards add column workflow jsonb not null default '{}';
alter table boards.cards add column workflow_revision bigint not null default 0;
alter table pi.threads add column plan_mode boolean not null default false;

-- Controls wait for the next submitted turn, so moving a working card never
-- resets the context of the turn still using it.
create function boards.workflow_controls(actions jsonb) returns jsonb
language plpgsql immutable as $$
declare a jsonb; result jsonb := '{}';
begin
    for a in select value from jsonb_array_elements(coalesce(actions, '[]')) loop
        case a->>'type'
        when 'enable_plan_mode' then result := result || '{"plan_mode":true}';
        when 'disable_plan_mode' then result := result || '{"plan_mode":false}';
        when 'reset_agent_context' then result := result || '{"reset_context":true}';
        when 'set_session_mode' then result := result || jsonb_build_object('access', a->>'mode');
        else null;
        end case;
    end loop;
    return result;
end $$;

create function boards.workflow_entry() returns trigger language plpgsql as $$
declare controls jsonb := '{}'; actions jsonb;
begin
    if tg_op = 'UPDATE' then
        if old.column_id = new.column_id then return new; end if;
        select events->'on_exit' into actions from boards.columns where id = old.column_id;
        controls := boards.workflow_controls(actions);
    end if;
    select events->'on_enter' into actions from boards.columns where id = new.column_id;
    new.workflow := new.workflow || controls || boards.workflow_controls(actions);
    new.workflow_revision := new.workflow_revision + 1;
    return new;
end $$;
create trigger workflow_entry before insert or update of column_id on boards.cards
for each row execute function boards.workflow_entry();

create table boards.workflow_messages (
    thread_id uuid not null references threads.threads(id) on delete cascade,
    request_id text not null,
    message jsonb not null,
    created_at timestamptz not null default now(),
    primary key(thread_id, request_id)
);

create or replace function boards.follow_step() returns trigger language plpgsql as $$
begin
    if new.status is not distinct from old.status then return null; end if;
    if new.status in ('running', 'waiting') then
        update boards.cards c set step = 'running', updated_at = now()
        from boards.columns k, boards.boards b, auth.projects p
        where c.thread_id = new.thread_id and k.id = c.column_id
          and b.id = c.board_id and p.id = b.project_id and p.boards
          and (c.step = 'sent' or (c.step is null and old.status not in ('running', 'waiting')
               and jsonb_array_length(coalesce(k.events->'on_turn_complete', '[]')) > 0));
    elsif new.status = 'idle' then
        update boards.cards set step = 'done', updated_at = now()
         where thread_id = new.thread_id and step = 'running';
        if found then perform pg_notify('anastro_boards', ''); end if;
    elsif new.status in ('failed', 'archived') then
        update boards.cards set step = null, updated_at = now()
         where thread_id = new.thread_id and step is not null;
    end if;
    if new.status in ('idle', 'failed', 'archived')
       and exists (select from boards.cards where reviewer_thread = new.thread_id and review = 'agent') then
        perform pg_notify('anastro_boards', '');
    end if;
    return null;
end $$;
