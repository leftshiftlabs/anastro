-- Live updates (docs/board-automation.md §2): hints on `anastro_live` that
-- something of a project changed, by ID, never the data. Each apid listens
-- once and fans them out to its org streams. Postgres folds identical
-- notifications within a transaction, so a statement touching a board's
-- cards many times sends one hint.
create function core.live_hint(kind text, project uuid, ids uuid[] default null, person uuid default null)
returns void language plpgsql as $$
declare
    payload text;
begin
    if project is null then
        return;
    end if;
    payload := json_build_object('kind', kind, 'project', project, 'ids', coalesce(ids, '{}'), 'user', person)::text;
    -- A notification carries at most 8000 bytes: past that, the project alone.
    if octet_length(payload) > 7900 then
        payload := json_build_object('kind', kind, 'project', project, 'ids', '{}'::uuid[], 'user', person)::text;
    end if;
    perform pg_notify('anastro_live', payload);
end $$;

create function boards.live_board() returns trigger language plpgsql as $$
declare
    r boards.boards;
begin
    r := coalesce(new, old);
    perform core.live_hint('board', r.project_id, array[r.id]);
    return null;
end $$;

create trigger live after insert or update or delete on boards.boards
    for each row execute function boards.live_board();

-- Columns and cards: their board's project. A board's deletion cascades to
-- them after the board's row is gone, and the board's own hint covers it.
create function boards.live_part() returns trigger language plpgsql as $$
declare
    board uuid;
begin
    if tg_op = 'DELETE' then
        board := old.board_id;
    else
        board := new.board_id;
    end if;
    perform core.live_hint('board', b.project_id, array[b.id])
       from boards.boards b where b.id = board;
    return null;
end $$;

create trigger live after insert or update or delete on boards.columns
    for each row execute function boards.live_part();
create trigger live after insert or update or delete on boards.cards
    for each row execute function boards.live_part();

-- Threads: made, renamed, archived, deleted, taken over.
create function threads.live_thread() returns trigger language plpgsql as $$
declare
    r threads.threads;
begin
    r := coalesce(new, old);
    perform core.live_hint('threads', r.project_id, array[r.id]);
    return null;
end $$;

create trigger live after insert or delete on threads.threads
    for each row execute function threads.live_thread();
create trigger live_update after update on threads.threads
    for each row when (old.* is distinct from new.*) execute function threads.live_thread();

-- What a thread is doing: its status, what it waits on, its model.
create function threads.live_run() returns trigger language plpgsql as $$
begin
    perform core.live_hint('threads', new.project_id, array[new.thread_id]);
    return null;
end $$;

create trigger live after insert on pi.threads
    for each row execute function threads.live_run();
create trigger live_update after update of status, waiting_on, model on pi.threads
    for each row
    when (old.status is distinct from new.status
          or old.waiting_on is distinct from new.waiting_on
          or old.model is distinct from new.model)
    execute function threads.live_run();

-- A person's pins, reads and snoozes: to them alone.
create function threads.live_user_state() returns trigger language plpgsql as $$
declare
    r threads.thread_user_state;
begin
    r := coalesce(new, old);
    perform core.live_hint('thread-state', t.project_id, array[t.id], r.user_id)
       from threads.threads t where t.id = r.thread_id;
    return null;
end $$;

create trigger live after insert or update or delete on threads.thread_user_state
    for each row execute function threads.live_user_state();

create function threads.live_pull_requests() returns trigger language plpgsql as $$
declare
    thread uuid;
begin
    if tg_op = 'DELETE' then
        thread := old.thread_id;
    else
        thread := new.thread_id;
    end if;
    perform core.live_hint('pull-requests', t.project_id, array[t.id])
       from threads.threads t where t.id = thread;
    return null;
end $$;

create trigger live after insert or update or delete on threads.pull_requests
    for each row execute function threads.live_pull_requests();
