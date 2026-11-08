-- Passkeys and OIDC sign-in, and step-up re-authentication (§18.2).

-- How each web session last proved its user, and when: the sign-in, or the
-- latest re-authentication. Sensitive actions need a recent passkey or OIDC one.
alter table auth.web_sessions
    add column auth_method text not null default 'device_code'
        check (auth_method in ('device_code', 'passkey', 'oidc')),
    add column auth_at timestamptz;
update auth.web_sessions set auth_at = created_at;
alter table auth.web_sessions alter column auth_at set not null;

-- A verified email, from an OIDC provider: what identities link to users by.
alter table auth.users add column email text;
create unique index users_email_idx on auth.users (lower(email));

-- WebAuthn credentials (webauthn-rs `Passkey`: the public key, its signature
-- counter and flags), each for one relying party ID: the UI's hostname, or
-- `localhost` for `anastroctl ui`.
create table auth.passkeys (
    id            uuid        primary key,
    user_id       uuid        not null references auth.users (id) on delete cascade,
    credential_id bytea       not null unique,
    rp_id         text        not null,
    name          text        not null,
    passkey       jsonb       not null,
    created_at    timestamptz not null default now(),
    last_used_at  timestamptz
);

create index passkeys_user_idx on auth.passkeys (user_id);

-- Invites and recovery links (§18.3): single-use, expiring links whose
-- holder registers a passkey as a user and is signed in. The link holds a
-- random token; only its SHA-256 hash is here.
create table auth.enrollments (
    id           uuid        primary key,
    token_hash   bytea       not null unique,
    kind         text        not null check (kind in ('invite', 'recovery')),
    -- Recovery: the user. Invite: the ID the new user gets.
    user_id      uuid        not null,
    email        text,
    org_id       uuid        references auth.orgs (id) on delete cascade,
    org_role     text,
    project_id   uuid        references auth.projects (id) on delete cascade,
    project_role text,
    issued_by    uuid        references auth.users (id) on delete set null,
    created_at   timestamptz not null default now(),
    expires_at   timestamptz not null,
    used_at      timestamptz
);

-- Ceremonies in progress: the server's half of each WebAuthn challenge,
-- single-use and short-lived, so any apid can finish what another started.
create table auth.webauthn_challenges (
    id         uuid        primary key,
    kind       text        not null check (kind in ('register', 'sign_in', 'reauth', 'enroll')),
    -- Who registers, or re-authenticates.
    user_id    uuid        references auth.users (id) on delete cascade,
    -- The web session re-authenticating.
    session_id uuid        references auth.web_sessions (id) on delete cascade,
    -- The invite or recovery link registering.
    enrollment_id uuid     references auth.enrollments (id) on delete cascade,
    rp_id      text        not null,
    state      jsonb       not null,
    expires_at timestamptz not null
);

-- An OIDC identity (issuer and subject) signs in as its user.
create table auth.oidc_identities (
    id           uuid        primary key,
    user_id      uuid        not null references auth.users (id) on delete cascade,
    provider     text        not null,
    issuer       text        not null,
    subject      text        not null,
    email        text,
    created_at   timestamptz not null default now(),
    last_used_at timestamptz,
    unique (issuer, subject)
);

create index oidc_identities_user_idx on auth.oidc_identities (user_id);

-- Authorization requests in progress. The browser holds the state (in the
-- redirect) and a binding secret (in a cookie); only their hashes are here,
-- with the PKCE verifier and nonce the callback needs.
create table auth.oidc_logins (
    state_hash    bytea       primary key,
    binding_hash  bytea       not null,
    provider      text        not null,
    purpose       text        not null check (purpose in ('sign_in', 'reauth', 'link')),
    user_id       uuid        references auth.users (id) on delete cascade,
    session_id    uuid        references auth.web_sessions (id) on delete cascade,
    nonce         text        not null,
    pkce_verifier text        not null,
    redirect_uri  text        not null,
    -- The browser's name, for the session it starts.
    name          text        not null,
    -- The UI path to return to.
    return_to     text        not null,
    expires_at    timestamptz not null
);
