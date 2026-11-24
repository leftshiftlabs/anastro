-- `revoked_before` kept with users and projects themselves (§18.4), as
-- service accounts already have it: any token or key about them issued
-- before it is refused. Threads and machines keep theirs in
-- `inference.revocations`.
alter table auth.users add column revoked_before timestamptz;
alter table auth.projects add column revoked_before timestamptz;

update auth.users u set revoked_before = r.revoked_before
from inference.revocations r where r.subject = 'user:' || u.id;
update auth.projects p set revoked_before = r.revoked_before
from inference.revocations r where r.subject = 'project:' || p.id;
delete from inference.revocations where subject like 'user:%' or subject like 'project:%';

-- Disabling a user revokes everything issued to them so far, so enabling
-- them again brings back their devices but none of their keys or tokens.
create function auth.revoke_on_disable() returns trigger language plpgsql as $$
begin
    if new.disabled_at is not null and old.disabled_at is null then
        new.revoked_before := greatest(old.revoked_before, clock_timestamp());
    end if;
    return new;
end $$;

create trigger revoke_on_disable before update of disabled_at on auth.users
    for each row execute function auth.revoke_on_disable();

-- Leaving an org (or being removed) revokes the personal inference tokens
-- made in it, so joining again doesn't revive them.
create function auth.revoke_personal_tokens() returns trigger language plpgsql as $$
begin
    update inference.tokens set revoked_at = now()
    where user_id = old.user_id and org_id = old.org_id and revoked_at is null;
    return null;
end $$;

create trigger revoke_personal_tokens after delete on auth.org_members
    for each row execute function auth.revoke_personal_tokens();
