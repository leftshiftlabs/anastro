-- Side chats (§14.14): a fork that asks a question beside its parent, listed
-- under it rather than in the project's threads; deleting the parent deletes
-- them (apid asks the sidecar first, §14.12).
alter table threads.threads add column side_of uuid references threads.threads (id) on delete cascade;

create index threads_side_of_idx on threads.threads (side_of, created_at desc) where side_of is not null;

-- `/clear` (§14.13): the thread's next message starts a new context.
alter table pi.threads add column clear_pending boolean not null default false;
