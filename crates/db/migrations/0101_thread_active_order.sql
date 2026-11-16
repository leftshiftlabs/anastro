-- Where each person put a thread among their active ones (§14.15), lowest
-- first; none until they move it, which keeps it in the order it was made.
alter table threads.thread_user_state add column active_order bigint;
