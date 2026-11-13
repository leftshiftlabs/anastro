-- A final checkpoint preserves files, not the machine's continued existence.
-- Keep deletions separately so earlier checkpoints remain available when
-- rolling back to before the deletion, including along a conversation fork.
create table threads.machine_deletions (
    thread_id       uuid   not null references threads.threads (id) on delete cascade,
    conversation_id bigint not null,
    entry_id        bigint not null,
    machine_id      uuid   not null,
    primary key (thread_id, conversation_id, entry_id, machine_id)
);

-- Recover existing agent deletions from the final checkpoint's task and its
-- successful tool result. A pending, denied or failed destroy isn't a deletion.
insert into threads.machine_deletions (thread_id, conversation_id, entry_id, machine_id)
select l.thread_id, l.conversation_id, l.entry_id, l.machine_id
from threads.checkpoint_links l
join pi.threads t on t.thread_id = l.thread_id
join pi.entries e on e.session_id = t.session_id and e.conversation_id = l.conversation_id
                 and e.record::jsonb ->> 'byTaskId' = l.entry_id::text
where exists (
    select from jsonb_array_elements(coalesce(e.record::jsonb -> 'model', '[]'::jsonb)) m
    where m ->> 'role' = 'toolResult' and m ->> 'toolName' = 'machine_destroy'
      and m ->> 'isError' = 'false'
      and m #>> '{content,0,text}' like 'destroyed %'
)
on conflict do nothing;

-- People's deletions already have a structured machine ID in the activity log.
insert into threads.machine_deletions (thread_id, conversation_id, entry_id, machine_id)
select distinct l.thread_id, e.conversation_id, e.id, l.machine_id
from pi.entries e
join pi.threads t on t.session_id = e.session_id
join threads.checkpoint_links l on l.thread_id = t.thread_id
                               and l.machine_id::text = e.record::jsonb #>> '{data,machine,id}'
where e.record::jsonb ->> 'kind' = 'anastro.activity'
  and e.record::jsonb #>> '{data,action}' = 'destroyed'
on conflict do nothing;
