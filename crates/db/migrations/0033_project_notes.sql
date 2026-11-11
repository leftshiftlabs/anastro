-- Each project's shared notes (§15.3): one rich-text document its members
-- keep in the panel's Notes tab, TipTap's (ProseMirror's) JSON. `version`
-- counts saves, so a save made from an older one is refused rather than
-- overwriting what someone else saved since.
create schema if not exists notes;

create table notes.project_notes (
    project_id uuid        primary key references auth.projects (id) on delete cascade,
    content    jsonb       not null,
    version    bigint      not null check (version > 0),
    updated_by uuid        references auth.users (id) on delete set null,
    updated_at timestamptz not null default now()
);
