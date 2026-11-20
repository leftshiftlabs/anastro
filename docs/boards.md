# Boards

Status: built as described, except where §9 says otherwise. The code is in
`crates/db/src/boards.rs`, `crates/api/src/cluster/boards.rs`,
`crates/anastroctl/src/boards.rs` and `web/src/routes/board.tsx`.

A project's threads are a list today (§15.2): each person orders, pins,
snoozes and settles them for themselves (§14.15). That works for following
conversations, but not for following work through stages: what's waiting to
start, what's being planned, what's in review, what's done. A **board** puts
a project's work in columns that everyone in the project shares, and a
column can hand each card that enters it to an agent, so a board can also be
a pipeline: one step plans, the next implements, the next reviews.

## 1. Goals and non-goals

### Goals

- Boards are a mode each project chooses: off by default, turned on by its
  owners (§2). Projects that don't want them see nothing of them.
- Anyone who can edit a project with boards on can make boards in it, as
  many as they want, from the web UI or `anastroctl`.
- A board's columns and the cards in them are shared by the project's
  members, unlike the per-person thread list.
- A card is a thread, or a draft that becomes one when it starts. A thread
  keeps working as it does now; the board adds where its work stands.
- A column can have a **step**: a prompt sent to each card's thread when the
  card enters, with its own model and effort, and optionally a move to the
  next column when the thread finishes.
- The same on every surface: the web UI (in a browser through
  `anastroctl ui`, in the desktop app, in the iOS app's phone layout),
  `anastroctl board`, and MCP clients through `anastroctl mcp serve`.
- The step automation runs in `apid`, so a card moved from the CLI or the
  phone gets the same step as one dragged in the browser.

### Non-goals (this version)

- Per-person boards. A board belongs to its project.

Issue sources, live pull request state, agents' board tools and review
gates were non-goals here; `docs/board-automation.md` adds them (§9).

## 2. Concepts

- **Board.** A project's, with a name (one line, at most 80 characters,
  unique in the project) and its columns in order. A project has none until
  someone makes one.
- **Column.** A name (at most 40 characters, unique on the board), a place
  among the board's columns, and optionally a step (§3). A board has 1 to 20.
- **Card.** On one board, in one column, at a place among that column's
  cards. It has a title (one line, at most 200 characters), a description
  (Markdown, at most 64 KiB), and a thread, or none.
  - A card without a thread is a **draft**: work written down but not started.
  - A thread is on at most one card per board. It may be on cards of
    different boards in its project.
  - Sub-agents (§14.16) and side chats aren't cards. A card's thread shows
    what its sub-agents wait on, as its sidebar row does.
  - Deleting a thread deletes its cards. Archiving one leaves them, shown as
    archived; unarchiving brings the thread back to where its card is.
  - Deleting a card or a board leaves its threads as they are.

### Turning boards on

Boards are off in every project until one of its owners (or an org owner or
admin) turns them on: in the project's settings (a **Boards** switch),
`anastroctl project boards on|off`, or `PATCH /v1/projects/{project}/settings
{"boards": true}`. The project's `boards` field says which they are, and the
change is an audit event (`project.boards`).

While they're off:

- The project shows nothing of boards: no board rows in the sidebar, no New
  board in its menu or the palette, no Add to board in a thread's menu. A
  board's link shows "Boards are off" with a link to the settings.
- Every board route answers 409 with the problem type
  `urn:anastro:problem:boards-off`, and the CLI says how to turn them on.
- Its boards are kept as they are. Cards keep their threads, and threads keep
  working. A step that finishes leaves its card `done`, and the step worker
  moves it on only once boards are on again.

Turning them back on brings everything back as it was.

### Who may do what

The project's roles (§18.5), as for threads:

| | Viewer | Editor |
|---|---|---|
| See boards, columns and cards (when boards are on) | ✓ | ✓ |
| Make, rename and delete boards and columns; set steps | | ✓ |
| Add, edit, move, start and remove cards | | ✓ |

A card's thread is the project's like any other: who can open it, steer it
and approve its commands doesn't change. Starting a card makes its thread as
the person who started it, so it acts as them.

## 3. Steps

A column's step has:

| Field | | |
|---|---|---|
| `prompt` | required | Sent to the card's thread when it enters the column. At most 16 KiB. |
| `model` | optional | The model the step's message asks for; the thread's otherwise. |
| `effort` | optional | Its effort; the thread's otherwise. |
| `access` | optional | `full` or `supervised`, for a thread the step starts; the cluster's default otherwise. A thread that exists keeps its own. |
| `advance` | `manual` (default) or `when_done` | `when_done` moves the card to the next column when the step's turn ends. |

When a card enters a column with a step, from another column or as a new
card:

1. **A draft** starts: a thread is made in the project, titled as the card,
   as the person who moved it, with the step's model, effort and access.
   Its first message is the card's title and description, then the step's
   prompt:

   ```
   # <card title>

   <card description>

   ---

   <step prompt>
   ```

2. **A card with a thread** gets the step's prompt as a message, queued
   behind whatever the thread is doing (§14.6's queue), sent by the person
   who moved it, with the step's model and effort.

A card's **step state** follows the turn the step started, kept on the card:

| State | Means |
|---|---|
| none | No step is under way: the column has none, it finished, or it was stopped. |
| `sent` | The message is on its way and the thread hasn't started on it. |
| `running` | The thread is working on it (or waiting on an approval or a question in it). |
| `done` | The turn ended, and `apid` hasn't moved the card on yet. |

- A thread that starts running moves a `sent` card to `running`. A message
  sent while the thread is already at work counts as `running` at once,
  since the queue runs into it without stopping.
- A thread that goes idle from working moves a `running` card to `done`.
  `apid` then takes it (§5): with `advance = when_done` it moves the card to
  the next column, as the person who moved it last, which runs that
  column's step; otherwise it clears the state. A card in the last column
  stays.
- A failed run clears the state: the card stays, and shows its thread's
  failure. Retrying the thread and moving the card again are both ways on.
- Stopping the thread (`abort`) clears it too, so stopping an agent never
  moves its card.
- Moving a card by hand clears whatever step it had, then runs the new
  column's.
- A column without a step does nothing to a card that enters. **Start** on a
  draft there makes its thread with the title and description alone.

Each step is a message in the thread like any other, so the thread's
timeline shows what each column asked, and rolling the thread back (§14.7)
works as usual. It doesn't move the card back.

### Templates

A new board gets its columns from a template, or the ones it's made with:

- `simple` (the default): Backlog, In progress, Review, Done. No steps.
- `pipeline`: Backlog; Plan (a prompt to investigate and write a plan
  without changing files, `when_done`); Build (a prompt to carry out the
  plan, run the tests and push a branch, `when_done`); Review (a prompt to
  review the branch's diff as a reviewer would and fix what it finds,
  `manual`); Done.

The prompts are a starting point, edited like any other step.

### 3.1 Explicit workflow events

Built: a column can set `events` independently of its optional step prompt.
The web column menu's **Edit step** has **Configure workflow events**.
The same settings are accepted by `POST …/columns` and `PATCH …/columns/{column}`,
and by `anastroctl board column events BOARD COLUMN --file events.json`.
`--off`, or `"events": null`, restores the existing prompt-on-entry and
`advance` behavior. An empty object disables automatic actions without
removing the prompt. Existing columns keep their behavior until events are set.

- `on_enter`: `auto_start_agent`, `queue_run`, `enable_plan_mode`,
  `reset_agent_context`, `set_session_mode`.
- `on_exit`: `disable_plan_mode`.
- `on_turn_start`: `move_to_next`, `move_to_previous`, `move_to_step`.
- `on_turn_complete`: the same moves, plus `disable_plan_mode`.

An action is an object with `type`. `move_to_step` also takes `column`,
a column UUID on the same board. `set_session_mode` takes `mode`, either
`supervised` or `full`, and changes existing threads too. `queue_run` can
supply `prompt`; otherwise it uses the column's step prompt. A run without
either uses the card's title and description. Each event may start one
turn or move once, and has at most eight actions. Invalid actions and
destinations are refused; a referenced destination cannot be deleted.
Create a board before configuring transitions that refer to its column IDs.

For example, a work column can start on entry and move to Review on completion:

```json
{
  "on_enter": [
    { "type": "reset_agent_context" },
    { "type": "set_session_mode", "mode": "supervised" },
    { "type": "auto_start_agent" }
  ],
  "on_turn_complete": [{ "type": "move_to_next" }]
}
```

Review can set `on_turn_start` to `[{"type":"move_to_previous"}]`.
Sending a queued message then moves its card back and sends the destination
prompt with the message as one turn. It does not also auto-start a second
turn or follow a chain of message-triggered moves. Retries with the same
request ID reuse the prepared message. Mid-turn steers do not run this event.
Board-generated prompts and review feedback do not run it either.

Entry controls are saved with the card's transition. They apply when its
next queued turn begins, including when the previous turn is still running
or the sidecar restarts. Context reset keeps the conversation log but
removes earlier messages from the model's context. Plan mode instructs the
agent to investigate and present a plan, blocks implementation tools, and
requires approval for shell commands even with full access or a remembered
allow rule. Read-only MCP tools, board reads, questions, and the task list
remain available. Leaving a planning column can disable plan mode for the
next turn. Pending controls wait while the project's boards are off.

Completion actions work for any turn in an explicitly configured column,
including one without a step prompt. Stopping or failing a turn does not
advance its card. All moves still respect dependencies and review gates;
a gate approval uses the configured completion destination. Shell-script
hooks and Kandev's Office participant fan-out are not part of these events.

## 4. API

Everything is under the project, so its roles decide (`x-resource` kind
`project`), and a board, column or card of another project is a 404. `{board}`
is the board's ID or its name. Only people call them: a service account's
key is refused (403), as for threads. Every
route is an MCP tool for `anastroctl mcp serve` (`x-mcp`) except deletes.

| Route | Role | |
|---|---|---|
| `GET /v1/projects/{project}/boards` | viewer | The project's boards, each with its columns and how many cards each has. |
| `POST /v1/projects/{project}/boards` | editor | `CreateBoard {name, template?, columns?}`: 201 `BoardDetail`. 409 for a name in use. |
| `GET /v1/projects/{project}/boards/{board}` | viewer | `BoardDetail`: the board, its columns, and its cards, each with its thread as the list has it for you (`Thread`, §14.15) and its linked pull requests. |
| `PATCH /v1/projects/{project}/boards/{board}` | editor | `{name}`. |
| `DELETE /v1/projects/{project}/boards/{board}` | editor | 204; its threads stay. |
| `POST …/boards/{board}/columns` | editor | `{name, position?, step?}`: at the end unless `position` (0-based) says otherwise. |
| `PATCH …/boards/{board}/columns/{column}` | editor | `{name?, position?, step?}`; `step: null` removes it. |
| `DELETE …/boards/{board}/columns/{column}` | editor | 204, or 409 while it has cards. |
| `POST …/boards/{board}/cards` | editor | `{title?, description?, column?, thread?}`: a draft, or `thread` placed on the board (its title by default). In the first column unless `column` says otherwise; runs that column's step. 409 for a thread already on the board. |
| `PATCH …/boards/{board}/cards/{card}` | editor | `{title?, description?, column?, position?}`. A new `column` is a move (§3); `position` (0-based, in the column it ends up in) places it, the end by default. |
| `POST …/boards/{board}/cards/{card}/start` | editor | Start a draft (§3), with its column's step if it has one. 409 for a card with a thread. |
| `DELETE …/boards/{board}/cards/{card}` | editor | 204; its thread stays. |

- Positions are renumbered by `apid` on every move, so clients send only the
  place they want.
- Two people moving the same card: the later move wins, as with renames.
- Starting can fail as `create_thread` does (no inference account, the
  sidecar down): the card stays a draft and the error is the response's.
- A step's message failing to send (the thread is archived, the sidecar is
  down) leaves the card moved and its step state clear, and the response is
  still 200 with `step_error` saying why, so a drag never snaps back for a
  reason the person can't fix by dragging.

## 5. Storage and the step worker

Migration `0105_boards.sql`, a `boards` schema:

```sql
create table boards.boards (
    id          uuid primary key,
    project_id  uuid not null references auth.projects (id) on delete cascade,
    name        text not null,
    created_by  uuid references auth.users (id) on delete set null,
    created_at  timestamptz not null default now(),
    updated_at  timestamptz not null default now(),
    unique (project_id, name)
);

create table boards.columns (
    id        uuid primary key,
    board_id  uuid not null references boards.boards (id) on delete cascade,
    name      text not null,
    position  integer not null,
    prompt    text,                         -- null: no step
    model     text,
    effort    text,
    access    text check (access in ('full', 'supervised')),
    advance   text not null default 'manual' check (advance in ('manual', 'when_done')),
    unique (board_id, name)
);

create table boards.cards (
    id          uuid primary key,
    board_id    uuid not null references boards.boards (id) on delete cascade,
    column_id   uuid not null references boards.columns (id),
    position    integer not null,
    title       text not null,
    description text not null default '',
    thread_id   uuid references threads.threads (id) on delete cascade,
    step        text check (step in ('sent', 'running', 'done')),
    moved_by    uuid references auth.users (id) on delete set null,
    created_by  uuid references auth.users (id) on delete set null,
    created_at  timestamptz not null default now(),
    updated_at  timestamptz not null default now(),
    unique (board_id, thread_id)
);
```

A trigger on `pi.threads`' status (as `threads.queue_push` is, migration
0099) keeps each card's step state: `running` or `waiting` moves `sent` to
`running`; `idle` from any other status moves `running` to `done` and rings
`pg_notify('anastro_boards')`; `failed` and `archived` clear it.

A draft's thread is made before the card knows it, so the trigger can miss
the start of its first run. Starting one marks its step `running` straight
away, and the worker's pass first sweeps: a `running` card whose thread has
gone idle since the card last changed is `done`.

Every `apid` runs a step worker (`crates/api/src/cluster/boards.rs`, like
`push::spawn`): it listens on `anastro_boards`, also wakes every 30 s, and
claims each `done` card with `update … set step = null where id = $1 and
step = 'done' returning`, so only one `apid` handles each. For a column with
`advance = when_done` it moves the card to the next column as `moved_by`,
running that column's step, provided that person is still one of the
project's editors; otherwise the card stays.

## 6. The web UI

The same UI is in the browser (`anastroctl ui`), the desktop app (§15.6) and
the iOS app (§15.7), so the board is built once and lays itself out for the
screen.

- **Finding boards.** Each project's folder in the sidebar lists its boards
  above its threads, one row each with a board icon, and a **New board**
  item in the project's menu. `⌘K` has "New board" and each board by name.
  A board is at `/projects/{project}/boards/{board}`.
- **Making one.** New board asks for a name and a template (§3), then opens
  it.
- **The board.** The page's top bar has the board's name (renamed in
  place), **Add card** and the board's menu (rename, delete). Columns sit
  side by side and scroll sideways. Each has its name, its card count, a
  step marker when it has one (its model, and ↦ for `when_done`), and a menu
  (rename, edit step, move left or right, delete when empty). An add column
  button follows the last.
- **Cards.** Each shows its title, its thread's status label as the sidebar
  row has it (`rowStatus`: Working, Approval, Input, Failed, Paused, Done),
  `Draft` for a draft, the step state (`Planning…` while a step is running,
  named for its column), the thread's model and effort, its linked pull
  requests (`#123`), and how long since its latest activity. A thread
  that's unread for you is marked as its row is.
- **Moving.** Cards drag between and within columns (`@dnd-kit`, already a
  dependency, as the sidebar drags threads; pointer, touch and keyboard
  sensors). Each card's menu also has **Move to** with the columns, which is
  what a keyboard or a screen reader uses. A move is optimistic and rolls
  back if the API refuses it; a `step_error` shows as a notice.
- **Opening a card.** A card with a thread opens the thread, with the board
  as the way back (the top bar's breadcrumb). A draft opens a dialog to edit
  its title and description, with **Start**.
- **From a thread.** The thread menu has **Add to board**, listing the
  project's boards and their columns.
- **Refreshing.** Live: the org's stream of hints
  (`docs/board-automation.md` §2) refetches a board as it changes. While
  the stream is down, an open board refetches every 5 s and shows a dot
  saying it isn't live.
- **A phone** (below 768 px, §15.7): one column fills the width, and the
  columns snap as you swipe between them, under a row of their names and
  counts that jumps to one. Dragging starts on a long press (250 ms) so a
  swipe still scrolls, and **Move to** is on every card.

## 7. `anastroctl board`

Boards are named within a project. `--project` (`-p`, `ANASTRO_PROJECT`)
defaults to the context's project, as for `thread`. A board is its
name or ID, and a column its name (case doesn't matter) or ID. A card is its
ID, a unique start or end of it, or its exact title; `show` prints each
card's last eight characters, since a v7 ID's first ones are the time it
was made.

```
anastroctl board list   [--project P]
anastroctl board create [--project P] NAME [--template simple|pipeline]
anastroctl board show   [--project P] BOARD          # columns and their cards, with status
anastroctl board rename [--project P] BOARD NEW
anastroctl board rm     [--project P] BOARD

anastroctl board column add  [--project P] BOARD NAME [--position N]
anastroctl board column edit [--project P] BOARD COLUMN [--name N] [--position N]
                             [--prompt TEXT | --prompt-file F | --no-step]
                             [--model M] [--effort E] [--access full|supervised]
                             [--advance manual|when-done]
anastroctl board column rm   [--project P] BOARD COLUMN

anastroctl board card add   [--project P] BOARD [TITLE] [--description TEXT | --description-file F]
                            [--column C] [--thread ID]
anastroctl board card move  [--project P] BOARD CARD COLUMN [--position N]
anastroctl board card start [--project P] BOARD CARD
anastroctl board card edit  [--project P] BOARD CARD [--title T] [--description TEXT]
anastroctl board card rm    [--project P] BOARD CARD
```

`show` prints each column with its cards, their status labels, step states
and thread IDs, so `anastroctl thread` can take one up. `--json` prints the
API's answer on all of them.

## 8. Tests

- `crates/api/tests/boards.rs`: roles (a viewer reads and can't write;
  another project's board is a 404); templates; column and card ordering
  through moves; deleting a column with cards is a 409; a thread on a board
  twice is a 409; deleting a thread takes its card.
- The step state machine against the trigger: a fake sidecar flips
  `pi.threads.status` through `running` and `idle`, and the worker moves a
  `when_done` card to the next column, which sends that column's prompt; a
  failed run and an abort don't move it; two workers move a card once.
- Web: `board.test.tsx` for the columns, a draft's dialog, Move to, the
  optimistic move and its rollback, and the phone layout; `sidebar.test.tsx`
  for the board rows and New board.
- `anastroctl`: argument parsing and name and prefix resolution.

## 9. Later

`docs/board-automation.md` adds the next part, built: live updates, board
tools for agents, review gates, dependencies and pull request rules, GitHub
and Linear issue sources, triggers, and notifications. Still later:

- Column limits (work in progress), filters by person, model or status, and
  swimlanes by repository.
