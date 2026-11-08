-- Every table needs a primary key (§6.4): logical replication, which a major
-- upgrade runs on (§6.5), replicates updates and deletes only by one. An
-- org-wide usage row has no workspace, so the key can't be (org, workspace).
alter table dwfs.usage add column id uuid primary key default gen_random_uuid();
