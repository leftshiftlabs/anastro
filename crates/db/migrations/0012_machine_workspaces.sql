-- Machines get their workspaces (§13.11, §14): each machine works on one
-- DWFS branch of its own workspace, and its committing bash calls record the
-- snapshots before and after (§14.5).

-- The workspace and the branch the machine mounts. A restore moves it to a
-- new branch of the same workspace (§14.8); the old ones stay its history.
-- Null for machines made without the filesystem: their files stay on their
-- host.
alter table machines.machines
    add column workspace_id uuid references dwfs.workspaces (id),
    add column branch_id    uuid references dwfs.branches (id),
    add constraint machines_workspace_branch_check
        check ((workspace_id is null) = (branch_id is null)),
    add foreign key (thread_id) references threads.threads (id) on delete set null;

create index machines_workspace_idx on machines.machines (workspace_id) where workspace_id is not null;

-- What a committing call's checkpoint answered: the branch head before and
-- after (`fs_before`, `fs_after`), or why there is none.
alter table machines.bash_runs
    add column fs_before        text,
    add column fs_after         text,
    add column checkpoint_error text;
