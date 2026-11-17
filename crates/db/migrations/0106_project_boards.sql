-- Boards are a mode a project's owners turn on (docs/boards.md §2), off by
-- default. Turned off, its boards stay as they are, hidden and still.
alter table auth.projects add column boards boolean not null default false;
