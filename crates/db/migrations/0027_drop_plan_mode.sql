-- Plan mode is gone: every thread works in build mode.
alter table pi.threads drop column mode;
