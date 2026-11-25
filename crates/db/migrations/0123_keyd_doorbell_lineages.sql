-- A new DWFS org or lineage rings `keyd` too, which wraps its OCK or LMK at
-- once (§13.9): a new machine's first mount needn't wait for the sweep.
create function dwfs.ring_keyd() returns trigger language plpgsql as $$
begin
    perform pg_notify('anastro_keyd', '');
    return null;
end $$;

create trigger ring_keyd after insert on dwfs.orgs
    for each row when (new.wrapped_ock is null) execute function dwfs.ring_keyd();

create trigger ring_keyd after insert on dwfs.lineages
    for each row when (new.wrapped_lmk is null) execute function dwfs.ring_keyd();
