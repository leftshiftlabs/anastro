-- Project notes edited live (§15.3): each is a Yjs document. `state` is
-- it compacted (Yjs's v1 update encoding); edits since are rows of
-- `project_note_updates`, inserted in order under a lock of the project's,
-- each announced on `anastro_notes` so every apid gives it to its editors.
-- `content`, the JSON of notes saved whole before, becomes the first
-- `state` once, under the lock, and is then left. `agent_access`: the project's agents may read
-- them (off until someone turns it on).
alter table notes.project_notes
    alter column content drop not null,
    alter column version drop not null,
    add column state        bytea,
    -- The newest edit `state` holds: an apid that's behind takes `state` too.
    add column compacted_through bigint not null default 0,
    add column agent_access boolean not null default false;

create table notes.project_note_updates (
    id         bigserial   primary key,
    project_id uuid        not null references auth.projects (id) on delete cascade,
    "update"   bytea       not null,
    by_user    uuid        references auth.users (id) on delete set null,
    at         timestamptz not null default now()
);

create index project_note_updates_idx on notes.project_note_updates (project_id, id);
