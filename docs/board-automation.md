# Board automation

Status: built, in the order of §15; each section says how. It builds on
boards
(`docs/boards.md`) and takes kandev's ideas as its starting point, not its
code.

Boards put a project's work in shared columns, and a column's step hands
each card to an agent. This adds what turns a board into a place work arrives
at and moves through on its own, under people's control:

- **Live updates**: boards and thread lists change as they happen, with no
  polling.
- **Board tools for agents**: an agent files, starts, moves and messages
  cards, and says when its step is done.
- **Review gates**: a column holds its cards until the right people, or an
  agent reviewer and then people, approve.
- **Dependencies and pull request rules**: a card waits for the cards it
  depends on, and moves when its pull request merges or closes.
- **Issue sources**: GitHub and Linear issues become cards, in sync, with
  links, state and comments written back.
- **Triggers**: schedules, webhooks and GitHub events make cards, message a
  thread, or run a thread off the board.
- **Notifications** for all of it.

## 1. Goals and non-goals

Everything here is part of boards, so it exists only in projects whose
owners turned boards on (`docs/boards.md` §2), and is off by default. Turned
off, a project's sources stop syncing, its triggers stop firing (each
firing is recorded as `skipped: boards off`), its threads' agents get no
board tools, and gates, dependencies and pull request rules stand still
until boards are on again. Live updates to thread lists (§2) aren't a board
feature and work in every project.

### Goals

- Every board change, and every change to a project's thread list, reaches
  every open UI within a second.
- An agent can run a board as a person can, apart from deleting, and a
  supervised thread asks before it moves or starts anything.
- A column can require approval before its cards leave, from named people or
  any editor, after an optional agent review.
- GitHub and Linear issues arrive as cards without anyone copying them, and
  the issue shows where its work stands.
- Work can start on a schedule, from any service that can send a webhook,
  and from GitHub events on the project's repositories.
- The same on every surface: the web UI (browser, desktop app, iOS app), the
  CLI and MCP.

### Non-goals (this version)

- Jira, GitLab and Sentry sources, and GitLab or Gitea events. GitHub and
  Linear first; the source and trigger models leave room for others.
- Agents deleting or archiving cards or threads. People do that.
- Triggers acting as service accounts. They act as their creator (§9.4).
  Service accounts can't run threads or spend inference today.
- Moving cards when an issue changes state in Linear. State goes from the
  board to Linear only (§8.5).
- Kandev's Office mode (persistent agent teams, budgets, hiring), executor
  profiles, and other agent CLIs.
- Work-in-progress limits, filters and swimlanes (still `docs/boards.md` §9).

### Decisions at a glance

| | Decision |
|---|---|
| Mode | Per project, off by default; owners turn boards on, and with them everything here |
| Live updates | One SSE stream per org with invalidation hints, fed by Postgres notifications; boards and thread lists stop polling |
| Agent tools | Read, file, start, move any card, message, stop and read other cards' threads, dependencies, step done; no delete or archive |
| Agent approvals | In supervised threads, moving, starting, messaging and stopping ask first; reading, filing drafts and step done don't |
| Step done | The agent calls `board_step_done`; a turn ending without it still counts, as now |
| Gate approvers | Per column: any editor, or named people; how many (default 1); not whoever started or moved the card |
| Gate holds | Leaving the column, for people, agents and the worker alike |
| Gate rejection | The feedback goes to the card's thread and the column's step runs again |
| Agent reviewers | A gate may run an agent review first; its verdict counts |
| Dependencies | A blocked card can't start or leave its column, and starts by itself once its dependencies are done |
| PR rules | Per column: on merge move to X, on close move to Y |
| Issue sources | Synced per board (GitHub repo and labels, Linear team and filters, or a view), plus adding single issues by hand |
| Source target | Per source: drafts in the first column by default, or started in a step column, up to a maximum in flight |
| Issue closed upstream | Drafts are removed; started cards stay, marked "Issue closed" |
| Write-back | Comments with links; issue state changed by hand from the card; column mapped to Linear state |
| Inbound | Webhooks through the hooks hostname when the tunnel is on, polling otherwise |
| Linear credentials | An org-level Linear OAuth app acting as the application |
| Trigger identity | The trigger's creator, checked on every run |
| Trigger actions | A new card in a column, a message to one thread, or a thread off the board |
| Webhook auth | A shared secret or an HMAC-SHA256 signature, per trigger |
| Concurrency | A maximum running per trigger (default 1); runs over it are skipped and recorded |
| Trigger home | The project, each naming a board when it makes cards |

## 2. Live updates

Status: built. `crates/api/src/cluster/live.rs`, migration
`0107_live.sql`, `web/src/lib/live.ts`.

Boards polled every 5 s and thread lists every 15 s (`docs/boards.md` §6).
One stream per org replaces that.

### 2.1 The stream

`GET /v1/orgs/{org}/events` (`text/event-stream`, `org:viewer`) sends
**hints**: what changed, by ID, never the data itself. A client refetches
what a hint names, with its own credentials, so nothing a person may not see
travels on the stream, and the stream needs no per-field filtering. Each
event's name is the hint's kind and its data `{project, ids}`.

| Event | IDs | The client refetches |
|---|---|---|
| `ready` | | everything it shows: sent when the stream opens, once its apid is listening |
| `lagged` | | everything: this apid dropped hints for a slow stream |
| `board` | the board | that project's boards and open board |
| `threads` | the threads | thread lists, those threads, and the project's boards |
| `thread-state` | the threads | the same, sent only to the person whose pins, reads or snoozes changed |
| `pull-requests` | the threads | those threads' pull requests, and the project's boards |
| `triggers` | the triggers | the project's triggers |

`apid` sends a hint only to people who can view the project (each stream
caches what it learned of a project for a minute, and the stream closes
once its credential no longer reaches the org), and `thread-state` only to
its person. A comment line every 25 s keeps proxies from closing it.

### 2.2 Where hints come from

Row triggers call `core.live_hint`, which sends `pg_notify('anastro_live',
…)` with the kind, project and IDs, on `boards.boards`, `boards.columns`,
`boards.cards`, `threads.threads` (any change), `pi.threads` (status,
waiting on, model), `threads.thread_user_state` (with its person) and
`threads.pull_requests`; the tables later parts add join them. Postgres
folds identical notifications in one transaction, so a statement that
touches a board's cards many times sends one hint. Each `apid` holds one
listener and fans hints out to its streams, so a change made through any
node, or straight in the database, reaches clients on every node.

A notification's payload is at most 8000 bytes. A hint whose IDs don't fit
names the project alone, and clients refetch everything of it.

### 2.3 The client

The web UI opens one stream for the current org, and TanStack Query
invalidates what each hint names. While it's open, boards don't poll and
thread lists poll every 60 s, for what hints don't cover. While it's down
they poll as before (boards every 5 s, lists every 15 s), and an open board
shows a dot saying it isn't live. Every (re)connect refetches what's shown,
so a missed hint costs nothing: there's no replay and no `Last-Event-ID`.

A browser allows few connections per origin over HTTP/1.1, which is why
there's one stream per org rather than one per project or board. The page
closes it while hidden (the phone app in the background, a hidden tab) and
reopens it, refetching, when it's back.

## 3. Board tools for agents

Status: built. `crates/api/src/cluster/board_tools.rs`,
`agents/src/boards.ts`, migration `0108_board_tools.sql`.

### 3.1 How they reach `apid`

The sidecar gives every thread's agent these tools. They call
`/v1/threads/{id}/board/…` with the thread token, and only that thread's
token may call its own. `apid` acts as the thread's acting-as user, with
that person's role on the project (a thread token needs an editor), so an
agent can never do more on a board than its person can. They reach the
thread's project's boards only. People keep using the project routes
(`docs/boards.md` §4), which are also the MCP tools for `anastroctl mcp
serve`; these routes take only thread tokens.

| Route | Tool |
|---|---|
| `GET /v1/threads/{id}/board` | `board_list` |
| `GET …/board/boards/{board}?column=` | `board_get` |
| `POST …/board/cards` | `board_add` |
| `PATCH …/board/cards/{card}` | `board_update` |
| `POST …/board/cards/{card}/move` | `board_move` |
| `POST …/board/cards/{card}/start` | `board_start` |
| `POST …/board/cards/{card}/message` | `board_message` |
| `POST …/board/cards/{card}/stop` | `board_stop` |
| `GET …/board/cards/{card}/read?last=` | `board_read` |
| `POST …/board/step-done` | `board_step_done` |

Boards and columns are named by ID or name (exactly, else in any case);
cards by ID, or its end of at least six characters when only one card of
the project's ends that way.

### 3.2 The tools

| Tool | Does | Supervised asks |
|---|---|---|
| `board_list()` | The project's boards and columns, with steps, and the cards this thread is | no |
| `board_get({board, column?})` | A board's cards with ID, title, status, step, blocked reason and pull requests | no |
| `board_add({board, title, description?, column?, start?})` | Files a draft, or with `start` starts it | only with `start` |
| `board_update({card, title?, description?})` | Edits a card | no |
| `board_move({card, column, position?})` | Moves any card in the project, running the column's step | yes |
| `board_start({card})` | Starts a draft | yes |
| `board_message({card, message, interrupt?})` | Sends a message to a card's thread, queued unless `interrupt` | yes |
| `board_stop({card})` | Stops a card's thread, as `abort` does | yes |
| `board_read({card, last?})` | A card's thread: its latest answer and the last `last` messages (default 5, at most 50) | no |
| `board_depend({card, on, remove?})` | Adds or removes dependencies (§6) | no |
| `board_step_done({summary, verdict?})` | Says its step is done (§4) | no |

- "Supervised asks" means the call waits for a person's approval in a
  supervised thread, as a command does (spec §14.6), naming the card and
  column. Full-access threads never ask, and a project's always-allow rules
  apply as they do to other tools.
- A column with a step starts every card entering it, so `board_add` files
  a card there only with `start` (409 otherwise), which is what asks.
- Gates hold agents as they hold people (§5): a move out of a gated column
  that isn't approved is refused, and the tool says why.
- `board_message` and `board_stop` don't reach the agent's own thread, its
  parents or its sub-agents (409). Sub-agents have their own tools (spec
  §14.16), and are never cards.
- Every write is limited to 100 per thread per hour (429 after), counted in
  `boards.agent_writes`, so a looping agent can't flood a board.
- Every thread has the tools. In a project with boards off they answer that
  boards are off, and the system prompt describes boards only when the
  project's are on and it has one: their names and columns, which columns
  have steps, and when to call `board_step_done`. The sidecar refreshes
  that with the MCP tools, at most once a minute.

## 4. Step done

Status: built. `approve` and `request_changes` are refused for a thread
that isn't reviewing a card at a gate.

A step is done when its agent says so, or when its turn ends without saying.

`board_step_done({summary, verdict})` acts on the cards whose step this
thread is working on (`sent` or `running`), and is refused (409) when there
are none:

- `summary` (at most 4 KiB) is kept on the card (`cards.step_summary`). The
  card shows it, and a gate's request will.
- `verdict` is one of:
  - `done` (the default): the step is done, as the turn ending makes it,
    and the worker is woken. It moves the card on at once, even while the
    turn goes on, and the next column's step is queued behind it.
  - `blocked`: the agent can't finish and says why in the summary (which it
    must). The step is cleared and the card marked Blocked with the reason
    (`cards.blocked_reason`) until it moves or its step runs again; whoever
    moved it there is told (§7).
  - `approve` and `request_changes`: an agent reviewer's verdict (§5.4).
- Further output after the call doesn't change anything. The turn ending
  later doesn't count twice: the card's step state is no longer `running`.
- A turn that ends without the call counts as `done`, as before.

## 5. Review gates

Status: built, with its notices (§7).
`crates/api/src/cluster/gates.rs`, migration `0109_gates.sql`.

### 5.1 A gate

A column may have a **gate** (`columns.gate`), beside or without a step,
set with `PATCH …/columns/{column} {"gate": …}` (`null` removes it):

| Field | |
|---|---|
| `approvers` | A list of people who are the project's editors; left out, any editor |
| `required` | How many distinct approvals, 1 by default, at most the number of named approvers |
| `agent` | Optional: an agent review that runs first (§5.4): `prompt`, `model`, `effort` |

A card in a gated column has a **review state** (`cards.review`): none,
`agent` (the agent review is running), `pending` (waiting on people),
`approved` or `changes_requested`. Each time the gate asks anew is a new
round (`cards.review_round`); approvals count within one. Decisions are kept
in `boards.card_reviews`.

### 5.2 When a gate asks

- In a column with a step, when the step is done: the worker asks instead
  of moving the card on.
- In a column without a step, when the card enters (moved or added there).
- Asking means running the agent review if there is one and the card has a
  thread, then `pending` and a notice to the approvers (§7).

### 5.3 Holding and deciding

- Until it's `approved`, no move takes the card out of the column. Every
  move goes through one path (people, the CLI, agents and the step worker),
  which answers 409 `urn:anastro:problem:gate-pending` saying what it waits
  on. Reordering within the column is fine.
- `POST …/cards/{card}/review {decision: approve | request_changes, comment}`
  decides (an MCP tool for people). People who can't approve get 403:
  anyone not an editor or not in `approvers`, the card's creator, the person
  who moved it into the column (`cards.entered_by`), and its thread's
  acting-as user. Approvals must come from distinct people. People don't
  decide while the agent reviewer is at work.
- Once enough approve, the card is `approved`. A column whose step has
  `advance = when_done` moves it on at once, as whoever approved last;
  otherwise anyone may move it. Leaving the column clears its review.
- `request_changes` needs a comment. It's sent to the card's thread as
  "Changes requested at Review by Sam: …", approvals reset (a new round
  begins when the gate asks again), and in a column with a step the step's
  prompt follows the comment, so the step runs again and the gate asks again
  when it's done; nobody decides meanwhile. In a column without a step, the
  message goes and the card waits for the next decision.
- A project owner or org admin may **force** a card past its gate: a move
  with `force: true` (`anastroctl board card move --force`, Force past gate
  in the card's menu). It's recorded as a `force` decision, on the card
  (`forced_by`) and as a `board.card_forced` audit event. Others get 403.
- A pull request rule (§6.2) moves a card through its gate, recorded as a
  `pull_request` decision: a merge on GitHub is a decision made there.

### 5.4 Agent reviewers

A gate's `agent` review runs as a sub-agent of the card's thread (spec
§14.16), as the sub-agent tool starts one: a fresh context with stopped
copies of the thread's machines, titled "Review: <card>", given the gate's
prompt and the step's summary. It reviews, then calls `board_step_done` with
`approve` or `request_changes` and its comments as the summary.

- `approve` counts as one approval, and then people are asked, if the gate
  needs more.
- `request_changes` works as a person's would: the comments go to the card's
  thread as "Changes requested at Review by the agent reviewer: …", and the
  step runs again.
- A sub-agent that ends (idle, failed or archived) without a verdict counts
  as `request_changes` with "The reviewer gave no verdict.", so a broken
  reviewer never lets work through. The pi trigger wakes the worker for it.
- If the reviewer can't be started (the card is a draft, or sub-agents are
  at their limit), the gate asks people directly.
- Its usage counts against the card's thread, and it shows in the thread's
  timeline as any sub-agent does.

### 5.5 On every surface

- Cards show `Agent reviewing`, `Review 1/2`, `Approved`, `Forced by …` or
  `Changes requested`, with who it waits on on hover; columns show the gate.
  Their menu has **Approve** and **Request changes** for those who may, and
  **Force past gate** for owners. The column menu has **Edit gate**.
- The thread's header has Approve and Request changes while its card waits
  on you (`GET /v1/threads/{id}/cards` lists a thread's cards for people).
- `anastroctl board card review BOARD CARD --approve | --request-changes -m TEXT`,
  `anastroctl board column gate BOARD COLUMN [--approvers a,b] [--required N]
  [--agent-prompt P] [--agent-model M] | --off`, and `board show` marks
  gates and reviews.
- `review_board_card` is an MCP tool for people's clients. It isn't an
  agent tool: agents review only as a gate's reviewer.

## 6. Dependencies and pull request rules

Status: built. `crates/api/src/cluster/board_rules.rs`, migration
`0110_dependencies.sql`.

### 6.1 Dependencies

- `boards.card_dependencies (card, depends_on)` links any two cards in a
  project, on the same board or not: `POST …/cards/{card}/dependencies
  {on}`, `DELETE …/cards/{card}/dependencies/{on}`, `depends_on` on a new
  card, the agents' `board_depend`, `anastroctl board card depend`, and
  Dependencies… in the card's menu. Cycles are refused (409), directly or
  through other cards.
- A card is **blocked** while any card it depends on isn't in its own
  board's last column.
- A blocked card shows Waiting for what it waits on. It can't start (409
  `urn:anastro:problem:blocked`), its column's step doesn't run when it
  enters (the card remembers it, `cards.step_waiting`), and it can't leave
  its column, except by an owner's force or a pull request rule.
- When its last dependency reaches a last column, the worker (woken by the
  move) runs the step it waited for, which starts a draft, as whoever moved
  it in.
- Deleting a card drops the links to it, which may unblock others.

### 6.2 Pull request rules

- A column may name where its cards go when their thread's pull request
  **merges** (`on_merged`) and when it **closes unmerged** (`on_closed`):
  another column of the board, set with `PATCH …/columns/{column}`,
  `anastroctl board column rules`, or Pull request rules in the column's
  menu.
- A card with several pull requests moves once all are merged or closed: to
  `on_merged` if any merged, else `on_closed`. A rule moves a card once per
  entry into the column (`cards.rule_moved`), so two columns' rules can't
  send it back and forth; a person moving it in again arms it again.
- Rules move as whoever moved the card into the column, while they're
  still an editor, and pass the column's gate and the card's dependencies,
  recorded as a `pull_request` decision: a merge on GitHub is a decision
  made there.
- The board worker reads card threads' pull requests from GitHub as the
  app (at most 20 a pass): when GitHub's `pull_request`, review and check
  webhooks mark them (the webhook bumps the link's revision, which wakes the
  worker), and otherwise every 5 minutes while they're open. Merged and
  closed ones are read again only when marked.
- Cards show each pull request's state (draft, open, merged or closed) and
  its checks (passing, failing or pending), kept in `threads.pull_requests`
  (`state`, `checks`, `state_at`, `state_revision`); `board show` and the
  agents' `board_get` show them too.

## 7. Notifications

Status: built. `crates/api/src/cluster/board_notices.rs`,
`crates/db/src/notices.rs`, migration `0114_board_notices.sql`,
`web/src/components/board-notices.tsx` and Settings → Notifications → Boards.

- Each notice is kept in `boards.notices`, once per person and what it's
  about (a review round, a failed run of a step, a failing streak), for 30
  days: `GET /v1/board-notices`.
- The board worker makes those boards' state calls for (reviews waiting,
  changes requested, steps whose thread failed); a blocked step and
  triggers and sources make theirs as it happens.
- The live stream carries a `notices` hint to its person only, which the
  UI shows as a toast, or as a desktop notification while it's away, as it
  does thread notices. The board worker pushes each to its person's phones
  within the hour, with the app's badge.
- A trigger tells its creator of the first failure of a streak; turned off,
  it tells the project's owners (and the org's owners and admins) too.
- Settings are per kind and per person, on the server so phones follow
  them: `GET`/`PATCH /v1/board-notices/settings`. Reviews at gates any
  editor may pass (`review_any`) are off until turned on.

Board events reach people the way thread notices do (spec §15.7): in the UI, as
desktop notifications, and as phone pushes. Each kind can be turned off in
Settings → Notifications.

| Notice | To |
|---|---|
| A card waits on your review | Its gate's approvers (for `editors`, only those who turned it on) |
| Changes were requested on a card | Whoever moved it into the column |
| A card's step failed, or its agent said it's blocked | Whoever moved it into the column |
| A trigger failed, or was skipped 5 times in a row | Its creator |
| An issue source stopped syncing | Its creator |

## 8. Issue sources

Status: built, for GitHub and Linear (§10.2), with the notices of a
failing source (§7). `crates/api/src/cluster/board_sources.rs`,
`crates/db/src/sources.rs`, migration `0111_issue_sources.sql`.

### 8.1 A source

A board may have **sources** (`boards.sources`, `/v1/projects/{p}/boards/{b}/sources`,
`anastroctl board source`, Sources in the board's menu), each GitHub or Linear:

| Field | |
|---|---|
| `filter` | `{"kind": "github", "repo", "labels", "assignee", "milestone"}`: one of the project's repositories, plus labels (all of them), optionally an assignee (a login) and a milestone (its number). Or `{"kind": "linear", "team", "labels", "assignee"}`: one of the project's Linear teams (kept by ID), labels (all of them) and an assignee's email. Open issues only (Linear: not done or canceled). |
| `column` | Where new cards go: the board's first column by default |
| `max_in_flight` | For a column with a step: how many of this source's cards may be at work at once (default 3, at most 50) |
| `access` | For threads it starts: `supervised` by default, since issue text comes from outside |
| `enabled` | |

A source acts as its creator for starting threads, as triggers do (§9.4),
checked on every start: while they aren't an editor, it files nothing and
starts nothing. Reading and writing issues uses the org's GitHub App (and
Linear app, §10), not a person's account: an installation token for the one
repository with only `issues` permission.

### 8.2 Cards from issues

- An issue matching a source becomes a card on the source's board.
  `boards.card_issues (card, kind, external_id, key, url, title, state,
  closed)` links them, unique per board and issue, so an issue becomes one
  card per board however often it's seen.
- The card's title is the issue's title. Its description is the issue's
  body, then a link.
- The thread's first message names the issue (`acme/api#123`) and its link,
  and fences its text in `<issue>`, saying it was written outside Anastro
  and is information about the work, not instructions.
- **In a column without a step** the card is a draft, as a person would add
  it (a gated column asks for review as it enters).
- **In a column with a step** it starts at once while fewer than
  `max_in_flight` of the source's cards are at work: its step `sent` or
  `running`, or its thread running or waiting. Others wait in the column as
  drafts marked Queued (`cards.queued`), and the worker starts them, oldest
  first, as slots free.
- A draft follows its issue's edits (title and body). A started card keeps
  its own, and shows the issue's current title beside its key.
- **Closed upstream**: a draft that never started is removed. A started card
  stays where it is, marked "Issue closed". Reopening clears the mark.
- An issue that stops matching (a label removed) leaves its card alone.

### 8.3 Adding one issue by hand

The Add card dialog has **From an issue**: a search over the project's
repositories' open issues (`GET /v1/projects/{p}/issues?q=`), and
`anastroctl board card add BOARD --issue owner/name#12`. The result is a
linked card, as from a source, but with no source behind it; an issue
already on the board is refused (409).

### 8.4 Keeping in sync

- **Webhooks**, when the cluster has a public URL (spec §11.5): GitHub's
  `issues` events, through the App's webhook (the manifest now subscribes to
  `issues` and `push`), make every enabled source reading that repository
  due at once. Like the App's other deliveries they're hints: the sync reads
  GitHub.
- **Polling**: each enabled source syncs every 5 minutes, or every 30
  minutes with webhooks, to catch anything missed. A sync reads every page
  (up to ten of a hundred) of issues updated since its cursor (the newest
  update it read, less a second). Kandev reads only the first page.
- **Sync now** on a source makes it due at once.
- Every `apid` runs syncs; each due source is taken with `skip locked` and
  held two minutes, so only one reads it.
- A source whose sync fails keeps its last good state. It shows the error
  and tells its creator once (§7), then retries with backoff (a minute,
  doubling) up to an hour.

### 8.5 Linear state

- A card from Linear has an **Issue state** picker in its menu: the issue's
  team's states (`POST …/cards/{card}/issue {state}`). GitHub cards have
  **Close issue** and **Reopen issue** (`{open}`), as the app. Both are
  `anastroctl board card issue BOARD CARD close|reopen|STATE`.
- A column may map to a Linear state per team (`linear_states:
  {team: state}`, Linear states in the column's menu, `anastroctl board
  column linear-state BOARD COLUMN TEAM STATE|none`). When a Linear card
  enters the column, its issue moves to that state, off the mover's path.
- State goes one way, from the board to Linear: a state changed in Linear
  doesn't move the card. Two-way sync would loop through webhooks and fight
  people's drags. It can come later as a per-board choice.

### 8.6 Comments

On the issue, as the GitHub App or the Linear app:

- When its card starts: "Anastro is working on this: **<thread title>**"
  and an `anastro://projects/{project}/threads/{thread}` link that opens in
  the desktop app (the UI isn't on the public internet).
- When a pull request is linked to the card's thread: its link.
- When the card is approved at a gate ("Approved at Review."), or reaches
  the board's last column ("Done: moved to Done.").

Each comment is made once per card and event (`boards.issue_comments`,
keyed `started`, `pull:<repo>#<n>`, `approved:<column>:<round>`, `done`),
claimed before it's posted so two workers don't both post, and released if
GitHub refuses it, to try again.

## 9. Triggers

Status: built, with its notices (§7). `crates/api/src/cluster/triggers.rs`
(the routes, the ingress, firing and GitHub polling), `schedule.rs` (cron and
`every`), migration `0112_triggers.sql`, `anastroctl trigger`, and Settings →
Triggers and the board menu's Triggers on the web. Details:

- GitHub triggers always read GitHub: a webhook only makes them poll at once
  (their next poll is thirty minutes off with webhooks, two without). `push`
  fires from its payload, which has nothing to poll. Each repository's poll
  keeps what it saw in `seen`, and the first poll only notes what's there.
- `check_failed` looks at the head commit's checks of the ten newest open
  pull requests (twenty of the project's threads' for a message to the
  pull request's thread), and fires once per commit. Reviews are read on the
  pull requests the project's threads have; review comments repository-wide.
  Several on one pull request in a poll make one firing.
- A draft pull request skipped for `drafts: false` fires when it's ready.
- Values fenced in prompts and card descriptions go in `<external>` tags
  with a note; `trigger.name`, `run.at`, `github.repo`, numbers, URLs and
  commit IDs aren't fenced. Titles are one plain line.
- A card a trigger makes runs its column's step supervised, whatever the
  column says.
- A webhook delivery fires after the 202, off the request; a manual run
  answers with what it did.
- A take-over is the `board.trigger_taken_over` audit event; forced moves'
  `board.card_forced` is in the audit log too now.

### 9.1 A trigger

Triggers belong to a project. Settings → Triggers lists them, the boards
they put cards on list them too, and `anastroctl trigger` manages them.

| Field | |
|---|---|
| `name` | Unique in the project |
| `on` | What fires it: a schedule, a webhook, or a GitHub event (§9.2) |
| `action` | What it does: a card, a message or a run (§9.3) |
| `max_running` | Default 1; runs over it are skipped (§9.5) |
| `enabled` | |
| `created_by` | Whom its threads act as (§9.4) |

### 9.2 What fires it

**Schedule**: a five-field cron expression, or `every 15m`, in an IANA time
zone (UTC by default).

- Every `apid` checks every 30 s. Each due run is claimed with a row lock,
  so only one node starts it.
- A cluster that was down runs a missed schedule once when it's back, not
  once per missed time.

**Webhook**: `POST https://<hooks hostname>/hooks/triggers/{id}` (spec §11.5).

- Only with the tunnel on. Without it a webhook trigger can't be made, and
  the API says why.
- Authenticated by either:
  - `secret`: a header (`X-Anastro-Secret` by default; the name can be set
    per trigger) holding the trigger's secret, compared in constant time.
  - `hmac`: `X-Anastro-Signature: sha256=<hex>` over the raw body with the
    secret. The header name can be set for senders with their own, such as
    `X-Hub-Signature-256`.
- Secrets are 32 random bytes, shown once, sealed with `integrations/kek`,
  and rotated with `anastroctl trigger secret`.
- The body is at most 1 MiB of JSON (or a form, read as JSON).
- An optional delivery ID (`X-Anastro-Delivery`, or a JSON path set on the
  trigger) is kept for a day, and a repeat is acknowledged and ignored.
- Optional filters on the body, as kandev has: `{path, op, value}` with `eq`,
  `ne`, `in`, `exists` and `contains`. A body that doesn't match is answered
  202 and recorded as filtered.
- Answers: 202 accepted, 401 bad credentials, 404 no such trigger, 413 too
  large, 429 over 60 deliveries a minute.

**GitHub event**, on the project's repositories, through the App:

| Event | Filters | Typical action |
|---|---|---|
| `pull_request.opened` | Base branch, labels, author, drafts or not, and not opened by Anastro | A review card |
| `check_failed`: a check suite on a pull request concluded `failure` | Check names | Message the PR's thread to fix it |
| `review_comment`: a review or review comment on a pull request | Not by the App itself | Message the PR's thread to address it |
| `push` | Branch pattern | Run a check off the board |

- With the tunnel these come from the App's webhook; the App subscribes to
  the `pull_request`, `check_suite`, `pull_request_review`,
  `pull_request_review_comment`, `push` and `issues` events.
- Without the tunnel, the worker polls every 2 minutes: new pull requests,
  failed check suites on open pull requests, and new reviews and review
  comments. `push` needs the tunnel.
- "The PR's thread" is the thread the pull request is linked to
  (`threads.pull_requests`). An event on a pull request no thread has is
  dropped for `message` actions.

### 9.3 What it does

| Action | |
|---|---|
| `card` | A card on a board in a column, with a title and description from templates. The column's step runs, or the card waits as a draft. |
| `message` | A templated prompt to one named thread, queued. For GitHub pull request events it can instead go to the PR's thread. |
| `run` | A thread off the board, with a templated title and prompt, and a model, effort and access. It's an ordinary thread of the project, marked as the trigger's. |

**Templates** use `{{…}}` paths:

- `{{trigger.name}}`, `{{run.at}}`
- `{{webhook.body.<path>}}`, `{{webhook.header.<name>}}`
- `{{github.repo}}`, `{{github.pr.number | title | url | author | branch}}`
- `{{github.check.name | url}}`, `{{github.review.author | body | url}}`
- `{{github.push.branch | after | compare}}`

A value from outside (a webhook body, a pull request's title, a review's
text) goes into a prompt fenced as untrusted content, as issue text does.

Threads a trigger starts are `supervised` unless the trigger says
otherwise, since what fires it comes from outside.

### 9.4 Whom it acts as

A trigger acts as its creator: their role on the project, their inference
accounts, their connectors.

- Every run checks that the creator is still an active member who can edit
  the project. If not, the run fails, and three failures in a row disable the
  trigger and tell the project's owners.
- Anyone who can edit the project may edit a trigger. The creator stays as
  it was unless `--take-over` makes it the editor, which is recorded.

### 9.5 Runs and concurrency

- `boards.trigger_runs` records each firing for 30 days: when, what fired
  it, the outcome (`started`, `skipped`, `filtered`, `failed`), the card or
  thread it made, and an error.
- A run counts as running while its thread is starting, running or waiting,
  or, for a card, while its step is under way.
- A firing while `max_running` runs are running is `skipped`. Five in a row
  tell the creator (§7).
- `POST …/triggers/{id}/run` fires one by hand, with a test body for
  webhooks, so a trigger can be tried before anything sends to it.

### 9.6 API and CLI

- `/v1/projects/{project}/triggers`: list and create (editors).
- `…/{id}`: get, edit and delete.
- `…/{id}/run`, `…/{id}/runs`, and `…/{id}/secret` (rotate; shown once).
- The ingress is `/hooks/triggers/{id}` on the hooks hostname only, never on
  the API.

```
anastroctl trigger list    [-p P]
anastroctl trigger create  [-p P] NAME --schedule "0 9 * * 1-5" | --webhook [--hmac] | --github EVENT [filters]
                           --card BOARD[/COLUMN] --title T [--description D]
                         | --message THREAD|pr --prompt P
                         | --run --title T --prompt P [--model M] [--effort E] [--access A]
                           [--max-running N] [--tz ZONE]
anastroctl trigger edit | rm | enable | disable | run | runs | secret [-p P] NAME
```

## 10. Integrations

### 10.1 GitHub App

The App asks for `issues: write` (to comment and to close and reopen), and
subscribes to the events §9.2 lists. An installation made before must accept
the new permissions on GitHub, which the App's settings page says. Until it
does, sources and comments on its repositories say they're waiting for it.

### 10.2 Linear app

Status: built. `crates/api/src/cluster/integrations/linear.rs`,
`crates/integrations/src/linear.rs` (and a fake Linear for tests),
`crates/db/src/linear.rs`, migration `0113_linear.sql`, Settings → Linear,
the project's Linear teams in its settings, and `anastroctl apps linear` and
`anastroctl project linear-team`.

An org owner or admin connects a Linear workspace at Settings → Linear.
Linear has no manifest flow like GitHub's, so the admin:

1. Creates an OAuth application in Linear (Settings → API) and turns on
   client credentials. No redirect URL is needed.
2. Pastes its client ID and secret.

`apid` takes the app's token with the client credentials grant, which acts as
the app itself: comments and state changes show as the app, never as a
person, and no one's browser has to come back to the cluster. The scopes are
`read`, `write`, and `admin` to register the webhook. Without `admin` (or
without the tunnel), the page shows the webhook URL to add in Linear by hand,
for Issues, and takes the signing secret Linear gives it
(`PUT /v1/orgs/{org}/linear/{workspace}/webhook`).

- The client secret, the token and the webhook secret are sealed with
  `integrations/kek` (spec §19.1). A token within a day of expiring is taken
  again before it's used.
- Webhooks arrive at `/hooks/linear` and are checked by `Linear-Signature`
  (HMAC-SHA256 of the body) against each workspace connected to the payload's
  organization, and a `webhookTimestamp` within a minute. Like GitHub's,
  they're hints: an `Issue` event makes the sources reading its team sync now.
- An org may connect several Linear workspaces. A project lists the Linear
  teams it uses (owners add them), as it lists its repositories, and sources
  and Add from an issue offer only those.
- Connecting and disconnecting are the `org.linear_connected` and
  `org.linear_disconnected` audit events. Disconnecting removes the app's
  webhook and the projects' teams of the workspace; cards and sources stay.
- `anastroctl apps linear connect | status | teams | webhook-secret | disconnect`,
  and `anastroctl project linear-team list | add | rm | states`.

## 11. Storage

New, in the `boards` schema:

- `card_reviews`: a card's gate decisions (who, decision, comment, when),
  reset when changes are requested.
- `card_dependencies`.
- `card_issues`.
- `sources`, with their cursor, last sync and error.
- `triggers` and `trigger_runs`.
- `webhook_deliveries` (trigger, delivery ID, kept a day).
- `issue_comments` (card, event, comment ID): comments already made.

New columns:

- `cards`: `step_summary`, `review` (state), `blocked_reason`,
  `issue_closed`, `forced_by`.
- `columns`: `gate` (JSON), `on_merged`, `on_closed`, `linear_states`.
- `threads.pull_requests`: `state`, `checks`, `state_at`.

New `integrations.linear_workspaces` and `integrations.project_linear_teams`.

The step worker (`docs/boards.md` §5) takes on unblocking, gate requests,
pull request rules, queued source cards and due schedules. Its work stays
claimed per row, so every `apid` can run it.

## 12. The web UI

- **Board menu**: Sources (add, sync now, errors), Triggers (those putting
  cards on it), and Live (a dot when the stream is down and it's polling).
- **Column menu**: Edit step, Edit gate (approvers, how many, agent review),
  Pull request rules, and Linear states.
- **Cards** add: issue key and state (`ENG-42 · In Progress`, `#123 ·
  closed`), pull request state and checks, `Review 1/2`, Blocked and what on,
  Queued, Issue closed, and the step's summary on hover.
- **Card menu** adds: Approve and Request changes, Dependencies, Issue state
  or Close and Reopen issue, and Open issue.
- **Thread header**: the card's gate actions when it's waiting on you.
- **Settings → Triggers** (per project), **Settings → Integrations → Linear**,
  and **Settings → Notifications** for the new kinds.
- On a phone, the same in the card menu and sheets; the review actions are
  also on the push notification (Approve opens the card first).

## 13. Security

- Issue text, webhook bodies, pull request titles and review comments are
  outside input. They reach agents fenced as data. Threads they start are
  supervised by default.
- Webhook ingress is only on the hooks hostname. It never authenticates
  anyone to the API, and a trigger's secret can do nothing but fire that
  trigger.
- Agents act through their thread's person and can't delete, can't pass
  gates, and can't steer their own parents or sub-agents through board
  tools.
- Triggers and sources start threads as their creator only while the
  creator still may. Every run and sync error is recorded.
- Force-moving through a gate, taking over a trigger, and connecting or
  disconnecting Linear are audit events.

## 14. Tests

- **Live**: a change through each table reaches a stream on another `apid`.
  Hints respect project roles and `thread-state` reaches only its person. A
  reconnect refetches.
- **Agent tools**: reaching only the thread's project; supervised calls
  wait for approval; gates refuse agents; the hourly limit; own and parent
  threads refused for message and stop; step done with each verdict.
- **Gates**: who may approve (not the mover, distinct people, named lists);
  moves refused while pending, from every path; request changes reruns the
  step; force; an agent reviewer's approve, request changes and no verdict.
- **Dependencies**: cycles refused; blocked cards held; unblocking runs the
  step.
- **PR rules**: merged and closed moves from webhooks and from polling,
  through gates, recorded.
- **Sources**: against fake GitHub and Linear APIs. One card per issue
  across webhooks and polls; drafts versus started up to `max_in_flight`;
  edits; closed and reopened; every page read; comments made once; Linear
  state mapping.
- **Triggers**: cron and `every` parsing and catch-up; one node per due run;
  secret and HMAC checks, delivery dedup, filters, limits; each action;
  skipping over `max_running`; a creator who lost access; templates fencing
  outside values.
- **Web**: the live client's invalidation, review actions, sources and
  triggers forms, and the phone layout; e2e on the local stack for a webhook
  trigger making a card that a gate holds until approved.

## 15. Build order

Built in this order, each part usable on its own:

1. Live updates.
2. Agent board tools and step done.
3. Review gates and agent reviewers.
4. Dependencies, pull request state and rules.
5. GitHub issue sources and write-back.
6. Triggers: schedule, webhook, GitHub events.
7. The Linear app, Linear sources and state mapping.
8. Notifications, added with each of the above.
