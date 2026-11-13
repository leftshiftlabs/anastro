-- One-off work uses the same permission and machine scope as project work,
-- created on demand for each person in an org.
alter table auth.projects add column one_off_for uuid references auth.users (id);
create unique index projects_one_off_for_idx on auth.projects (org_id, one_off_for);
