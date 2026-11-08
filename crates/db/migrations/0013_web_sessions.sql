-- Web sessions (§18.2): a browser signed in as a user by a same-origin cookie.
-- The cookie holds a random token; only its SHA-256 hash is stored, so the
-- database never holds a session that works.
create table auth.web_sessions (
    id           uuid        primary key,
    user_id      uuid        not null references auth.users (id) on delete cascade,
    token_hash   bytea       not null unique,
    -- The browser, as it described itself when signing in.
    name         text        not null,
    -- The device that approved the sign-in.
    approved_by  text        not null,
    created_at   timestamptz not null default now(),
    last_seen_at timestamptz not null default now(),
    -- The absolute lifetime; the idle timeout counts from `last_seen_at`.
    expires_at   timestamptz not null,
    revoked_at   timestamptz
);

create index web_sessions_user_idx on auth.web_sessions (user_id);

-- Pending web sign-ins: the device login of §18.3 the other way round. The
-- browser shows `code` and polls with a secret only it holds (`secret_hash`);
-- a signed-in device approves the code, and the browser's next poll turns the
-- approval into a session, once.
create table auth.web_logins (
    id           uuid        primary key,
    code         text        not null unique,
    secret_hash  bytea       not null unique,
    name         text        not null,
    created_at   timestamptz not null default now(),
    expires_at   timestamptz not null,
    approved_by  uuid        references auth.users (id) on delete cascade,
    -- The device that approved it.
    approved_via text,
    approved_at  timestamptz
);
