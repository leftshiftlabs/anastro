-- The cluster secret store (§8.2): each value sealed with a random data key
-- (DEK) of its own, and the DEK wrapped by the cluster KEK (`secrets/kek`),
-- which only secretd holds. Postgres and its backups see ciphertext only.
-- A secret's versions are rows; a write keeps the version before it, for
-- consumers still reading it, and drops older ones.

create schema if not exists secrets;

create table secrets.secrets (
    path        text        not null,
    version     integer     not null check (version > 0),
    -- XChaCha20-Poly1305 under the DEK (version byte, 24-byte nonce,
    -- ciphertext and tag), bound to the path and version.
    ciphertext  bytea       not null,
    -- The DEK, sealed the same way under the KEK, bound to the same.
    wrapped_dek bytea       not null,
    -- Which KEK wrapped it: 8 bytes derived from it, so a rekey finds what
    -- it hasn't re-wrapped yet (§8.3).
    kek_id      bytea       not null,
    -- The services that read it (§8.6), as whoever set it named them.
    consumers   text[]      not null default '{}',
    -- When the secret was first set: the same on each of its versions.
    created_at  timestamptz not null default now(),
    -- When this version was written.
    rotated_at  timestamptz not null default now(),
    primary key (path, version)
);

create index secrets_kek_idx on secrets.secrets (kek_id);
