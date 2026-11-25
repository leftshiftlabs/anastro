-- A user's name is never a UUID (§18.1), as org, project and service-account
-- names aren't: paths and commands take a user by ID or name, so a name that
-- parses as someone else's ID would act on them. `not valid` leaves any such
-- name from before alone.
alter table auth.users add constraint users_name_not_uuid
    check (name !~* '^(urn:uuid:)?[{]?[0-9a-f]{8}-?[0-9a-f]{4}-?[0-9a-f]{4}-?[0-9a-f]{4}-?[0-9a-f]{12}[}]?$') not valid;
