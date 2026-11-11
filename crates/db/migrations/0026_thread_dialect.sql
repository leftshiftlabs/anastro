-- Which gateway endpoint a thread's model calls go to, and the org account
-- that serves its model, as apid found them (§17.3, §14.9). Null for
-- Chat Completions and whichever account the gateway picks.
alter table pi.threads
    add column dialect text check (dialect in ('responses', 'chat_completions', 'messages')),
    add column account uuid;
