-- Since when its workspace's oldest snapshot not yet Portable was sealed, as
-- its host reports it (§13.7): a forced move resumes from before it. Null
-- while everything is Portable, or nothing reports.
alter table machines.machines add column unportable_since timestamptz;
