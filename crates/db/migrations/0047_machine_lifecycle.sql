alter table machines.machines
  add column capabilities text[] not null default '{}',
  add column retained boolean not null default false;
alter table auth.projects add column machine_defaults jsonb not null default '{}';
create index machine_archive_candidates on machines.machines (creator_id)
  where creator_kind = 'thread' and desired_state <> 'destroyed' and not retained;
