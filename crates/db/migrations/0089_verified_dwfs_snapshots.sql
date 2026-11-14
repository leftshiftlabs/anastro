-- Bind catalog admission to the exact snapshot object checked in storage.
-- Null means an object that has never passed verification; commits and
-- portable transitions require all fields.
alter table dwfs.snapshots
    add column verified_at timestamptz,
    add column verified_object_size bigint check (verified_object_size >= 0),
    add column verified_object_digest text check (verified_object_digest ~ '^[0-9a-f]{64}$'),
    add column verified_manifest_digest text check (verified_manifest_digest ~ '^[0-9a-f]{64}$'),
    add column verified_body_digest text check (verified_body_digest ~ '^[0-9a-f]{64}$'),
    add constraint snapshot_verification_complete check (
        (verified_at is null
         and verified_object_size is null
         and verified_object_digest is null
         and verified_manifest_digest is null
         and verified_body_digest is null)
        or
        (verified_at is not null
         and verified_object_size is not null
         and verified_object_digest is not null
         and verified_manifest_digest is not null
         and verified_body_digest is not null)
    );

-- Existing portable rows predate authenticated snapshot admission. Fail
-- closed after upgrade; an identical commit retry verifies the object and
-- the normal MarkPortable retry restores portability.
update dwfs.snapshots
   set portable_at = null,
       state = case when state = 'portable' then 'sealed' else state end
 where portable_at is not null;

alter table dwfs.snapshots
    add constraint portable_snapshot_is_verified check (
        portable_at is null or verified_at is not null
    );
