-- The node whose apid runs each bash call (§14.10). Only that apid finishes
-- a call's record, so when it starts again it marks the calls it left
-- running interrupted, and a retry with the call's key gets that record
-- instead of waiting for one nothing would write.
alter table machines.bash_runs add column apid_node text;

create index bash_runs_apid_idx on machines.bash_runs (apid_node) where status = 'running';
