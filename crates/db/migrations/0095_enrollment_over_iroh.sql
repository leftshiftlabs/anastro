-- Enrollment over iroh (§18.3). A new device is approved by its key, so the
-- public device-login codes go. An invite or recovery link carries a key whose
-- public half is kept here, so links issued before can't be redeemed.
drop table auth.device_logins;
delete from auth.enrollments where used_at is null;
alter table auth.enrollments
    alter column token_hash drop not null,
    add column endpoint_id text unique;
