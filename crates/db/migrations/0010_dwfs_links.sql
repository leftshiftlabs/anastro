-- DWFS's catalog in the engine's formats, and thread checkpoint links tied to
-- the snapshots they keep (§13.3, §13.11, §14.5).

-- A ref manifest as GC reads it: each ID's change in references relative to
-- the parent snapshot. Tree nodes are sets (+1 added, -1 removed); blocks are
-- counted, since one block can back many file ranges. A snapshot reaches the
-- IDs whose sum along its ancestry is positive.
alter table dwfs.manifest_entries add column refs bigint;
update dwfs.manifest_entries set refs = case when removed then -1 else 1 end;
alter table dwfs.manifest_entries alter column refs set not null;
alter table dwfs.manifest_entries drop column removed;

-- A link keeps its snapshot (§13.11): GC deletes a snapshot row first, and
-- this makes that fail while a link references it. Links to snapshots the
-- catalog never had can't be followed, so they go.
delete from threads.checkpoint_links l
 where not exists (select from dwfs.snapshots s where s.id = l.snapshot_id);
alter table threads.checkpoint_links
    add constraint checkpoint_links_snapshot_fk
    foreign key (snapshot_id) references dwfs.snapshots (id);
