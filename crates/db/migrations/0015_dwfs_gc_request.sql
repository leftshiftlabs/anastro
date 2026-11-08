-- `anastroctl fs gc --now` (§13.12): the schedd leader runs a pass while a
-- request is waiting, and a pass that started after it clears it.
alter table dwfs.state add column gc_requested_at timestamptz;
