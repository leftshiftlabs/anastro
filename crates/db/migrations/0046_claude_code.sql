alter table inference.accounts drop constraint accounts_kind_check;
alter table inference.accounts add constraint accounts_kind_check
    check (kind in ('codex-oauth', 'openai-api-key', 'anthropic-api-key', 'claude-code'));
