-- A Garage PutObject has no atomic create-if-absent operation. Gate immutable
-- DWFS objects on this row instead. The gateway commits a digest reservation
-- before calling Garage, then keeps this row locked through the object write.
-- A null committed_at is an interrupted operation that only identical bytes
-- may resume.
create schema if not exists objects;

create table objects.garage_put_once (
    store text not null,
    object_key text not null,
    digest bytea not null check (octet_length(digest) = 32),
    size bigint not null check (size >= 0),
    committed_at timestamptz,
    primary key (store, object_key)
);
