-- Anastro's MCP server is for devices only now (§18.2): `anastroctl mcp serve`
-- reaches `/mcp` over iroh. Drop inbound MCP OAuth and the tokens it issued.
delete from auth.api_tokens where id in (select token_id from auth.mcp_access_tokens);
drop table auth.mcp_access_tokens;
drop table auth.mcp_codes;
drop table auth.mcp_authorizations;
drop table auth.mcp_clients;
drop table auth.mcp_public_admission;
