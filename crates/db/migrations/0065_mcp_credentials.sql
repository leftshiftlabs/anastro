-- A header may be shared or supplied independently by each person.
alter table integrations.mcp_servers drop constraint mcp_servers_auth_check;
alter table integrations.mcp_servers add constraint mcp_servers_auth_check
    check (auth in ('none', 'header', 'user_header', 'oauth'));
