-- The address a user's commits use (§19.2): one of their verified GitHub
-- emails, or null for the account's no-reply address. Relinking the same
-- account keeps it; linking another account clears it.
alter table integrations.github_users add column commit_email text;
