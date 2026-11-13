-- Stored shell text is never policy syntax. Only explicitly typed tool-wide
-- rules can match every call; bash rules always match their literal command.
alter table threads.allow_rules
    add column kind text not null default 'exact'
        check (
            kind = 'exact'
            or (kind = 'tool' and tool like 'mcp\_\_%' escape '\')
        );

-- The old API encoded MCP-wide approval as pattern='*'. Migrate that sentinel
-- to a typed rule. Bash patterns remain literal, including trailing stars.
update threads.allow_rules
set kind = 'tool'
where tool like 'mcp\_\_%' escape '\' and pattern = '*';
