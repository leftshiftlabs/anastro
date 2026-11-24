-- A new org rings `keyd` (§13.13), which gives it its KEK at once; the
-- 5-second sweep stays as the fallback, for when no `keyd` is listening.
create function auth.ring_keyd() returns trigger language plpgsql as $$
begin
    perform pg_notify('anastro_keyd', new.id::text);
    return null;
end $$;

create trigger ring_keyd after insert on auth.orgs
    for each row execute function auth.ring_keyd();
