-- A stack is explicit and scoped to one thread and repository.
alter table threads.pull_requests add column depends_on bigint;
alter table threads.pull_requests add constraint pull_request_dependency
    foreign key (thread_id, repo, depends_on)
    references threads.pull_requests (thread_id, repo, number) on delete set null (depends_on);
alter table threads.pull_requests add constraint pull_request_not_own_parent
    check (depends_on is null or depends_on <> number);
alter table threads.pull_requests add column revision bigint not null default 0;
