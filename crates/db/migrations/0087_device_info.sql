-- What a device says about itself (kind, hostname, OS, model), to tell a
-- phone from a laptop in the device list. A pending login carries it until
-- it's approved.
alter table auth.devices
    add column info jsonb not null default '{}';
alter table auth.device_logins
    add column info jsonb not null default '{}';
