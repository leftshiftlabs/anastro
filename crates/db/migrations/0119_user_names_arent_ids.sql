-- A user's name is never a UUID (§18.1), as org, project and service-account
-- names aren't: paths and commands take a user by ID or name, so a name that
-- parses as someone else's ID would act on them. Any such name from before
-- gets its user's own ID beside it, in brackets, which no ID parses as.
update auth.users set name = name || ' [' || id || ']'
where name ~* '^(urn:uuid:)?[{]?[0-9a-f]{8}-?[0-9a-f]{4}-?[0-9a-f]{4}-?[0-9a-f]{4}-?[0-9a-f]{12}[}]?$';

alter table auth.users add constraint users_name_not_uuid
    check (name !~* '^(urn:uuid:)?[{]?[0-9a-f]{8}-?[0-9a-f]{4}-?[0-9a-f]{4}-?[0-9a-f]{4}-?[0-9a-f]{12}[}]?$');
