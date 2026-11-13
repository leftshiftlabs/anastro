-- Admission keys for unauthenticated authentication flows. The API stores
-- only SHA-256 digests of transport sources, never client addresses or
-- forwarding-header contents.

alter table auth.device_logins
    add column source_hash bytea not null
        default decode(repeat('00', 32), 'hex')
        check (octet_length(source_hash) = 32);

alter table auth.webauthn_challenges
    add column source_hash bytea not null
        default decode(repeat('00', 32), 'hex')
        check (octet_length(source_hash) = 32);

alter table auth.oidc_logins
    add column source_hash bytea not null
        default decode(repeat('00', 32), 'hex')
        check (octet_length(source_hash) = 32);

create index device_logins_source_idx
    on auth.device_logins (source_hash, expires_at);
create index webauthn_challenges_source_idx
    on auth.webauthn_challenges (source_hash, expires_at);
create index oidc_logins_source_idx
    on auth.oidc_logins (source_hash, expires_at);
