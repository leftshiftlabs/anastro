-- The built-in DWFS key provider (§13.13): one KEK per org, sealed with the
-- DWFS root key, which only keyd holds. The OCKs and LMKs the KEKs wrap live
-- in the DWFS catalog (§13.9).

create schema if not exists keyd;

create table keyd.org_keks (
    org_id      uuid        primary key references auth.orgs (id) on delete cascade,
    -- XChaCha20-Poly1305 under the root key, bound to the org; null once shredded.
    sealed      bytea,
    -- Which root key sealed it: a key derived from it, 8 bytes.
    root_key_id bytea       not null,
    created_at  timestamptz not null default now(),
    -- An org whose KEK is destroyed never gets another (`anastroctl fs org shred`).
    shredded_at timestamptz,
    check ((sealed is null) = (shredded_at is not null))
);
