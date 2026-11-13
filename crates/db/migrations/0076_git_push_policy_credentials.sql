-- Previously issued contents-write credentials must not bypass newly enabled enforcement.
alter table integrations.git_tokens add column guest_write boolean not null default false;
update integrations.git_tokens set guest_write = write;
