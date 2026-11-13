-- A pairing key (§15.7): what a phone's QR code carries. It lives minutes,
-- and does one thing: replace itself with the key the phone makes and keeps.
alter table auth.devices
    add column pairing boolean not null default false;
