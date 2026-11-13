alter table machines.machines
  add column capabilities text[] not null default '{}',
  add column retained boolean not null default false;
alter table auth.projects add column machine_defaults jsonb not null default '{}';
create index machine_archive_candidates on machines.machines (creator_id)
  where creator_kind = 'thread' and desired_state <> 'destroyed' and not retained;

-- Pins can also be created by runners and the filesystem API. Serialize all
-- of them with archive expiry, rather than relying on one API handler.
create function machines.lock_pinned_workspace() returns trigger language plpgsql as $$
begin
  perform m.id from machines.machines m join dwfs.snapshots s on s.workspace_id = m.workspace_id
    where s.id = new.snapshot_id order by m.id for update of m;
  return new;
end $$;
create trigger lock_pinned_machine before insert or update on dwfs.pins
  for each row execute function machines.lock_pinned_workspace();
