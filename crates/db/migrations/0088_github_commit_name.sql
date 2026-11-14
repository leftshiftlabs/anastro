-- The name a user's commits use (§19.2), or null for their GitHub profile's
-- name (else login). It's theirs, so relinking any account keeps it.
alter table integrations.github_users add column commit_name text;
