-- Orgs deleted with their DWFS state (§18.8): the KEK is shredded and the
-- catalog rows are gone, but objects under `o/<org>/` stay until GC deletes
-- them, `delete_after` later (§13.12), and then the row. No foreign key: the
-- org is gone.
create table dwfs.deleted_orgs (
    org_id     uuid        primary key,
    deleted_at timestamptz not null default now()
);
