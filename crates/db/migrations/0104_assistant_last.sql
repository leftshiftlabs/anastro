-- What the assistant spec left (docs/assistant.md): the account its threads
-- use (§6.8), the memory a notice relied on (§5.5), and what auto-review let
-- through, to show beside the call and undo (§6.3).

alter table assistant.assistants
    -- When several of the org's accounts serve its models, the one to use.
    add column account uuid references inference.accounts (id) on delete set null;

alter table assistant.outbox
    -- Memory paths the notice relied on.
    add column memory text[] not null default '{}';

alter table assistant.reviews
    -- The call it reviewed (`<thread>/<task>`), which names what it made.
    add column call       text,
    add column undone_at  timestamptz,
    add column undone_by  text;
