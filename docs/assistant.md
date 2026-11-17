# The assistant: a per-user always-on agent

Status: **draft design; a prototype of all five phases is built (§15).** `§3.3` is a section of this document; `spec §14.6` one of `docs/spec.md`. Decisions are marked **D1**, **D2**, … and collected in §13.

## 1. What it is

Every person gets an **assistant**: an agent that keeps working while they're away. It wakes on events and timers, remembers what it has learned, acts with that person's access and no more, and messages them only when something is worth their attention.

Anastro already runs agents. What the assistant adds is the layer *above* threads: it watches the person's threads, pull requests and connected apps, starts and steers threads for them, and tells them what happened. Claude Duet can see Claude sessions on your computers but can't direct them; this one can.

What it's for, concretely:

- **"Your agents overnight."** A morning brief: which threads finished, which failed and why, which PRs merged, which wait on you.
- **Nudges.** A thread has waited on your approval for two hours; CI failed on a PR one of your threads opened; a reviewer asked for changes.
- **Delegation.** "When the reviewer on #412 replies, address the comments." The assistant sets a follow-up, wakes on the review event, and starts or steers the thread that owns the PR.
- **Answers.** "What's going on with the auth refactor?" from the phone, answered from the threads, PRs and its own notes.
- **Connected apps.** Read-only check-ins of the person's connectors (Linear, Sentry, …) on a schedule, surfacing what matters.

**Not in v1:** a browser or computer of its own (it delegates machine work to threads), payments, an email address or phone number of its own, several assistants per person, and voice.

### 1.1 Prior art

| | Claude Duet | OpenAI dots | Hermes Agent | Anastro assistant |
|---|---|---|---|---|
| Runs on | Cloud VM with a browser | Cloud computer per dot; local access opt-in | One long-lived gateway daemon on a host | Control plane (Pi Durable); machines only through threads it starts |
| Wakes | Checks accounts every few hours; morning brief | Schedules; idle "proactive research" | 60 s cron ticker; agent-set wakeups; process-exit watchers | Event inbox (§3) and timers (§4) |
| Memory | Imported from Claude account | Inherited and self-formed; **not inspectable** | `MEMORY.md`/`USER.md`, hard-capped, frozen per session | Per-user files in Postgres, editable in the UI (§5) |
| Acting | Shows the exact action before send/pay/sign/delete | Per-action rules; read-only while proactive | Dangerous-command approvals over chat; deny when unattended | Action classes with auto-review; proactive runs read-only (§6.3, §6.4) |
| Reaching you | One thread, topic channels, push | ChatGPT, Slack, Teams | 25+ chat platforms | Assistant view, OS notifications, push (§7) |

The design follows Anthropic's [Building always-on agents](https://claude.com/resources/articles/building-always-on-agents): an agent that is **mostly asleep**, waking for bounded **runs**, with five pieces of plumbing around an ordinary agent loop: an inbox, timers, memory, permissions and an outbox. Two habits are taken from Hermes: commit an event before acknowledging it, and advance a timer before running it.

## 2. Model

```mermaid
flowchart LR
    subgraph Sources
      EV["core.events<br/>thread status, github.*"]
      TM["assistant.timers"]
      CK["check-in schedule<br/>(connectors)"]
    end
    EV -->|"consumer cursor"| IN[("assistant.inbox")]
    TM -->|"due: enqueue, advance"| IN
    CK --> TM
    IN -->|"sweeper: claim batch,<br/>one run at a time"| RUN["Run thread<br/>(Pi Durable, acting as the user)"]
    MEM[("assistant.memory")] -->|"snapshot at start"| RUN
    RUN -->|"memory_write"| MEM
    RUN -->|"timer_set"| TM
    RUN -->|"threads, PRs, connectors<br/>(as the user)"| API["apid"]
    RUN -->|"notify / silence / ask"| OUT[("assistant.outbox")]
    OUT -->|"dispatcher"| U["Assistant view · OS notification · push"]
    U -->|"reply"| HOME["Home thread"]
    HOME --> MEM
    HOME --> TM
```

- **An assistant** is one row per person per org (`assistant.assistants`, **D1**), with its settings (§9) and a **home thread** in the person's one-off project (`auth.projects.one_off_for`, migration 0042). **Each person opts in**: it exists only once they turn it on, through a short setup (working and quiet hours, projects, model, morning brief time). Nobody can turn it on for someone else.
- **The home thread** is the conversation with the person. It's a thread like any other (spec §14), of kind `assistant_home`, left out of the sidebar as side chats are (spec §14.14), and shown in its own view (§10). It is where the person talks to the assistant, where the assistant's notices appear, and where replies resume work.
- **A run** is one bounded wake-up for background work: a fresh thread of kind `assistant_run`, a child of the home thread (`spawned_by`, as sub-agents are, spec §14.16), started with the assistant's memory and the batch of events that woke it. It ends in one of three ways: it **notifies** (§7), it stays **silent**, or it **waits** on an approval or question. Then it's done, and the assistant sleeps (**D2**).
- **Nothing runs between runs.** No sidecar task, no machine, no tokens. An assistant with nothing to do costs a row.

Why a fresh thread per run rather than turns on the home thread:

- **Cost.** A check-in every few hours misses the prompt cache whatever we do. A fresh run pays for the system prompt, memory and its events; a turn on the home thread would pay for the whole conversation, compacted or not.
- **Isolation.** A run reads untrusted text (PR comments, connector results). Keeping it out of the home conversation means an injected instruction lives and dies with one run, and the run's narrower permissions (§6.4) bound what it can do.
- **Waiting doesn't block.** A run waiting on an approval is just a waiting thread. The next event starts another run (§3.3), as the article's deferred tool calls do.
- **History.** Each run is a thread the person can open: what woke it, what it read, what it did.

The home thread sees the runs through its tools (`assistant_runs`, `thread_entries`) and through the notices in its context (§7.4), so "why did you tell me that?" has an answer.

## 3. Inbox

### 3.1 Table

`assistant.inbox`:

| Column | |
|---|---|
| `id` | bigserial |
| `assistant_id` | |
| `source` | `thread`, `github`, `timer`, `checkin`, `feedback`, later `webhook` |
| `dedupe_key` | From the source: the event ID, `timer:<id>:<fire_at>`, a GitHub delivery ID. `unique (assistant_id, dedupe_key)` |
| `subject` | What it's about, for re-authorization: `thread:<id>`, `pull_request:<id>`, `connector:<name>` |
| `payload` | jsonb, a summary for the model: never secrets, and untrusted text marked as such (§6.5) |
| `available_at` | When it may be claimed: now plus the batching window (§3.3) |
| `status` | `pending` → `claimed` → `done`, or `dropped` with a reason |
| `run_thread_id` | The run that took it |
| `note`, `grant_id` | From the watch or timer that asked for it (§4.4, §6.4), else null |

The inbox carries what the assistant **wasn't told directly**. The person's own messages go to the home thread through the thread API as they do today (spec §14.6: Pi's queue, steering and batching already do what an inbox would), and approval decisions and answers resume the waiting run thread in place as they do for any thread.

### 3.2 Writers

- **The events consumer** (`assistant-events`): the first consumer to use `core.consumer_offsets` as spec §6.7 describes, reading `WHERE id > last_id` up to the safe watermark on the `anastro_events` doorbell or every few seconds. It maps each event to the assistants that subscribe to it (§8) and inserts their inbox rows in the same transaction as it advances its cursor, so an event is never lost or doubled. It runs on the `schedd` leader, as the only consumer today does.
- **The timer sweeper** (§4).
- **Feedback** from the person on a notice (§7.5).

### 3.3 The worker

Every `apid` sweeps, as `limit_recovery` does (`crates/api/src/cluster/limit_recovery.rs`): every 2 s, and on the doorbell, `FOR UPDATE SKIP LOCKED` over assistants that have claimable inbox rows and **no run at work**. For each, in one transaction:

1. **Re-authorize.** The person is enabled and still in the org; each row's `subject` is still visible to them (spec §18.5). Rows that aren't are `dropped` (`no_access`), so an event about a project they've left never reaches a model.
2. **Batch.** Claim every claimable row, up to 50, oldest first. Several quick events become one run that answers once.
3. **Start the run** through the sidecar with request ID `assistant-run:<first inbox id>`, so a retry after a crash finds the run already started rather than starting a second.
4. Mark the rows `claimed` with the run's ID; once the sidecar has the run, `done`.

**One run at a time per assistant** (`assistant.assistants.active_run`). Events that arrive while one works wait for the next run; they don't interrupt it. A run that is **waiting** on a person no longer counts as at work, so it doesn't hold the next run up. The person's own messages are never queued behind a run: they go to the home thread.

**Batching window.** A row is claimable `[assistant] batch_window` after it arrives (30 s by default), so a burst (a PR review with twelve comments, five threads finishing together) wakes one run. Timers and `high` events skip the window.

**Failures.** A run that fails to start leaves its rows `pending` with `attempts` bumped and a backoff, as `limit_recovery` backs off; after 5 attempts they're `dropped` (`start_failed`) and the assistant's status says so. A run thread that fails midway is a failed thread like any other; its rows stay `done`: they were delivered, and rerunning a run with side effects is not safe (spec §14.10).

## 4. Timers

### 4.1 Table

`assistant.timers`:

| Column | |
|---|---|
| `id`, `assistant_id` | |
| `kind` | `follow_up` (once) or `schedule` (recurring) |
| `name` | Unique per assistant for schedules (`morning-brief`, `checkin`) |
| `at` / `every` | A time for follow-ups; for schedules the schedule syntax of spec §4 extended with weekdays (`daily 08:00`, `weekdays 08:00`, `every 4h`), parsed by `config/src/schedule.rs` |
| `timezone` | The person's, from the assistant's settings |
| `note` | What to do when it fires, written by whoever set it |
| `next_fire_at` | |
| `created_by` | `user` or the run or home thread that set it |
| `grant_id` | A pre-approval the person confirmed (§6.4), else null |
| `model` | Optional, for this schedule's runs (§6.8) |
| `enabled` | |

### 4.2 Firing

The same sweep as the inbox, `SKIP LOCKED` over timers with `next_fire_at <= now()`. In one transaction: insert the inbox row (`timer:<id>:<next_fire_at>` as its dedupe key), then **advance `next_fire_at`** for a schedule or delete a follow-up. A crash after the commit can't fire twice; one before it fires on the next sweep.

**Missed slots.** After the cluster was down: a schedule fires once for its latest missed slot if that's within its grace (half its period, between 2 minutes and 2 hours), and otherwise skips to its next. Nobody wants six morning briefs at noon.

**Quiet hours** (§9) delay a timer's run, not just its notification, unless it's `high`.

### 4.3 Who sets them

- **The person**, in the assistant's settings or by asking ("brief me at 8 on weekdays").
- **The assistant**, with `timer_set({at | every, note, name?})`, `timer_list` and `timer_cancel`, from the home thread or a run. Limits: at most 50 per assistant, and schedules the assistant sets no more often than every 15 minutes; a follow-up at least a minute away.
- **Built in**, created with the assistant and editable like the rest:
  - `morning-brief`, `weekdays 08:00` local, off until the person sets it in onboarding;
  - `checkin`, which reads the person's connectors (§8.3) (**D3**). It's **off until the person turns it on**; then it runs `every 4h` within working hours by default, and the person may set it to any schedule (no more often than every 15 minutes) or limit it to some connectors;
  - `dream`, weekly (§5.4).

### 4.4 Watches

A follow-up on an event rather than a time ("when the reviewer on #412 replies") is a **watch**: `assistant.watches (id, assistant_id, subject, events, note, grant_id, until)`, set with `watch_set({subject, events, note, until?})` and removed with `watch_cancel`. The events consumer (§3.2) delivers events on a watched subject even when the default subscriptions (§8) wouldn't, and stamps the inbox row with the watch's `note` and `grant_id`, so the run knows why it woke and what it may do (§6.4). A watch ends at `until` (at most 14 days), when the assistant cancels it, or when its subject is gone (thread deleted, PR closed). A watch may carry a timer as its deadline ("if nobody reviews by Friday, tell me"), which fires only if the watch hasn't.

## 5. Memory

### 5.1 Store

`assistant.memory` holds files: `(assistant_id, path, content, version, updated_by, updated_at)`, and `assistant.memory_revisions` keeps the previous content of each change for 30 days, so any change can be seen and undone. Memory lives in Postgres with the rest of the thread data (spec §6.6) and is backed up with it (spec §7).

| Path | Holds | Written by |
|---|---|---|
| `instructions.md` | How the person wants the assistant to behave: what matters, what to ignore, tone, when to ping | The person (**D4**) |
| `user.md` | What it has learned about them: role, projects, preferences, corrections | The assistant |
| `tasks/<slug>.md` | One per piece of ongoing work: what's done, what's left, the threads, PRs and timers involved | The assistant |
| `notes/<slug>.md` | Anything else worth keeping | The assistant |

**Store only what can't be looked up again.** Threads, PRs, their status and history are in Anastro already, so memory holds pointers (`thread:<id>`, `pr:<repo>#<n>`) and what they mean to the person, not copies.

**Caps.** 4 KiB for `instructions.md` and `user.md` each, 8 KiB per task or note, 64 KiB in all. A write past a cap is refused, with what's there, so the assistant has to curate rather than append. Hermes's experience is that the cap is what keeps memory useful.

### 5.2 Loading

At the start of every run and of every home-thread conversation (after a `/clear` or compaction too), the system prompt gets a **snapshot**: `instructions.md` and `user.md` in full, and an index of the rest (path, first line, last updated). Tasks and notes are read on demand. The snapshot doesn't change during the conversation, so the prompt cache stays valid; writes are on disk at once and in the next run's snapshot.

The last notices sent (§7.4) are added too, so the assistant knows what it already said.

### 5.3 Tools

`memory_read(path)`, `memory_write(path, content, expected_version?)`, `memory_edit(path, old, new)` (an exact replacement, as the Edit tool does) and `memory_delete(path)`. Writes carry the tool call's idempotency key (spec §14.9), so a retried write lands once, and a stale `expected_version` is refused with the current content. Every memory tool is `replay: "safe"`.

### 5.4 Dreaming

The weekly `dream` timer starts a run whose task is curation: read the week's runs and the home thread (`search_threads`, `thread_entries`), the notices sent and the person's feedback on them (§7.5), then rewrite `user.md`, close finished tasks and merge duplicates. It may not notify, except to say that it changed `instructions.md`, which it can only propose (**D4**). Its changes are revisions like any other, so a bad pass is undone in one click.

### 5.5 The person sees all of it

Settings → Assistant → Memory lists every file, with its history; the person reads, edits, deletes and undoes. **Forget everything** deletes all of it and its revisions. A notice the assistant sends can say which memory it relied on. A proposed change to `instructions.md` is an approval in the home thread showing the diff (**D4**). The main complaint about dots is that memory can't be inspected; this one can.

## 6. Permissions

### 6.1 Who it acts as

The home thread and each run are threads acting as the person (spec §18.6): their tokens carry the person as `acting_as`, they reach the inference gateway, connectors and machines as any thread does, and they lose access when the person does (`revoked_before`). Neither ever approves an action or answers a question (`forbid (principal is Thread, action == Action::"thread.approve", resource)`): only the person does.

### 6.2 What it may reach

A thread today reaches only its own project. The assistant needs the person's other projects, so assistant threads get a new role, `assistant`, alongside `thread`, which:

- **reads** threads, entries, PRs, machines and project notes in the **projects the person has added to it** (**D5**), where they are at least `viewer`. The list starts with the person's one-off project, where the home thread lives; adding a project is a setting only the person changes (the assistant can suggest one in a notice, never add it). Removing one drops its pending events at the next claim (§3.3);
- **starts threads** (`create_thread`) and **sends or steers** (`send_message`, `steer_thread`) in those projects where the person is `editor`: any thread the person could steer themselves, a teammate's included (**D6**). `person()` (`crates/api/src/cluster/threads.rs:311`) admits `Principal::Thread` of kind `assistant_*` for these operations alone, as the person it acts as. What it sends is the person's, marked as through their assistant: the entry's `sent_by` is `assistant:<person>`, so the thread's log and its owner see who sent it and how. Threads it starts act as the person;
- uses **its own** operations: memory, timers, notify, runs.

It can't: approve or answer anything, take over a thread, change access modes or allow rules, reveal or save secrets, manage members, tokens or devices, or reach another person's assistant. Cedar rules state each of these, with tests in `crates/api/tests/policy.rs`.

### 6.3 Action classes and auto-review

Supervised mode (spec §14.6) asks before every connector call, read-only ones included, and every `bash`, commit and PR comment. Almost everything the assistant does is a connector call or a thread operation, so supervised mode would ask at every step. Full access would ask at none. The assistant's threads have an access mode of their own, `assistant`, which gates by **what an action does**, the way Duet and dots do, and has a model review the actions in between.

**Classes.** Every tool an assistant thread can call has a class: built-in tools by declaration, MCP tools from their annotations.

| Class | Examples | Default rule |
|---|---|---|
| `read` | Thread, entry, PR and project reads; `search_threads`; MCP tools with `readOnlyHint`; `memory_read` | **act** |
| `self` | Memory writes, timers, watches, `notify` | **act** |
| `delegate` | `create_thread`; `send_message` and `steer_thread` on the person's own threads; `agent_spawn` | **act** in the home thread; runs follow §6.4 |
| `outward` | MCP tools without `readOnlyHint`; PR comments; `send_message` and `steer_thread` on a teammate's thread | **review** |
| `destructive` | MCP tools with `destructiveHint`; deleting or archiving a thread; cancelling a teammate's work | **ask** |
| `never` | Approving or answering anything, secrets, members, tokens, devices, access modes, allow rules | refused (§6.2) |

An MCP tool with no annotations is `outward`. The person can move a class between **act**, **review** and **ask** in settings, except that `destructive` can't be set to **act**, and `never` doesn't move. They can also set one tool's rule (an assistant's own allow rule, which a project's allow rules don't affect). "Always allow" on an approval sets that tool to **act**.

**Auto-review.** A **review** call goes first to a reviewer model, which answers `approve`, `deny` with a reason, or `escalate`:

- **What it sees.** The person's messages in the home thread, `instructions.md`, the confirmed grant if any (§6.4), and the proposed call: tool, arguments, its description and annotations, and the summary the agent gives. It does **not** see tool results or event payloads. Those are where injected instructions come from, so the reviewer judges the call against what the person asked for, not what a web page or PR comment said.
- **What it asks.** Did the person ask for this, or would they plainly want it? Does it go to the right recipient, thread or record? Does it share more than the task needs? Is it reversible? These are the checks dots' auto-review makes on an outgoing message.
- **`approve`** runs the call. **`deny`** returns the reason to the agent as a denied approval does (spec §14.6), so it can find a safer way. **`escalate`** turns it into an ordinary approval for the person, with the reviewer's concern shown above it.
- **It fails closed.** A reviewer error, a refusal, a timeout (20 s) or an unparseable answer escalates.
- **What it costs.** The reviewer is `review_model` (§6.8), by default the smallest model the org's accounts serve. Each review is a model call on the thread, counted in the budget (§6.7).
- **What's recorded.** Each review is an `anastro.auto-review` entry on the thread (verdict, reason, reviewer model) and an audit record (spec §18.7). The thread's log shows "Approved by review" beside the call, and **Undo** where the tool can be undone.
- **How it's tuned.** The assistant view counts reviews by verdict, and how often the person overruled an escalation (approved what the reviewer doubted) or flagged an approved call afterwards (**Shouldn't have** on the entry, which also becomes feedback, §7.5). Those counts are the eval set for the reviewer's prompt.

**Where it applies.** In the home thread, the classes above. In background runs, §6.4 narrows them first: a proactive run treats `delegate` and `outward` as **ask**, and a granted action is **review**ed against its grant, so the reviewer checks that a call matches what the person asked for, not only that it's in scope. Threads the assistant starts or messages keep their own access mode: `assistant` access belongs to the assistant's threads, not to the work it hands off.

### 6.4 Proactive runs are read-only

Following dots, the trigger decides what a run may do, on top of the classes (§6.3):

| Run started by | May, without asking | Asks first |
|---|---|---|
| A person's message in the home thread | Its action classes' **act**, and **review** when the reviewer approves (§6.3) | **ask**, and what the reviewer escalates |
| A follow-up the person asked for (**pre-approved**) | `read`, `self`; the actions the person's request named, on the threads and PRs it named, once the reviewer approves each against the grant | Anything beyond them; `destructive`; what the reviewer escalates |
| Any other event or timer (**proactive**) | `read`, `self` | Everything else: `delegate`, `outward` and `destructive` all ask |

This is dots' split (**D7**): unprompted work is read-only, and what the person explicitly asked for is pre-approved.

- **Pre-approval is recorded, not inferred.** When the person asks for a follow-up ("when the reviewer on #412 replies, address the comments"), the assistant sets the timer or subscription with a `grant`: the actions (`send_message`, `steer_thread`, `create_thread`), the subjects (`thread:<id>`, `pr:<repo>#412`) and the person's words, quoted. The home thread shows the grant for the person to confirm before it's saved, as an approval (`Allow your assistant to message "Fix flaky auth test" when #412 gets a review?`). A grant lasts until its timer or task ends, at most 14 days, and the assistant view lists the live ones, each revocable.
- **A run's permissions come from what woke it.** A run woken only by rows carrying a grant gets those actions on those subjects; a batch mixing granted and ungranted rows gets the narrower set for the ungranted ones. The gate checks the grant on each call (`context.grant`), so the model can't widen it.
- **"Asks first"** is an ordinary approval on the run thread (spec §14.6). It reaches the person as a notice (§7) and resumes when they decide.
- **The receiving thread's own mode still applies.** A pre-approved `send_message` to a thread doesn't approve what that thread then does; its own approvals ask as usual.

### 6.5 Untrusted input

Event payloads and connector results are data, not instructions: they're placed in the run's first message inside marked blocks ("content from GitHub, written by others"), never in its system prompt. Combined with §6.4, an injected instruction can at most get the assistant to tell the person something or ask them to approve something, and the approval shows exactly what it would do.

### 6.6 No machines of its own

Assistant threads start with no machines (as all threads do, spec §14.1) and the assistant's prompt steers it to delegate machine work: starting a thread in the right project, or a sub-agent (spec §14.16), each with its own machines and approvals. It has `bash` only through such threads.

### 6.7 Budget

An assistant has a daily budget (§9): model usage across its home thread and runs, read from `inference.usage` (per thread already, spec §17.3), with runs counted when they start. At 80% it notifies once; at 100% proactive runs stop until the next day, timers skipped and events kept, and the home thread keeps working. Runs use the model and account the person chose (§6.8); an account that's `limited` pauses runs as `limit_recovery` pauses threads (**D8**).

### 6.8 Model

The person chooses the assistant's model, as they choose a thread's (spec §14.6), from the models the org's inference accounts serve (`GET /v1/inference/models`, spec §17.1):

| Setting | Used by | Default |
|---|---|---|
| `model`, `effort`, `fast` | The home thread | The org's default account's first model, as a new thread gets (spec §14.9) |
| `run_model`, `run_effort`, `run_fast` | Background runs | Unset: the same as `model` |
| A schedule's `model` (§4.1) | That timer's runs | Unset: `run_model` |
| `review_model` | Auto-review (§6.3) | The smallest model the org's accounts serve |

Any model the org's accounts serve may be chosen; there is no separate allowlist for assistants, and the daily budget (§6.7) is the cost control.

- **A cheaper model for background work.** Most runs are check-ins that end in silence, so `run_model` lets the person pay less for them than for the conversation: a small model for the `checkin` schedule, say, and a strong one for the home thread and the morning brief. The settings page shows each with its tokens over the last week from `inference.usage`, so the choice is informed.
- **Changing it.** A new `model` switches the home thread as a message with `model` does (spec §14.6): its next model call uses it. Runs read the settings when they start, so a run at work keeps its model. A model change is an audited setting like the rest (spec §18.7).
- **Which account.** As for any thread, `apid` picks the account from the model (spec §14.9); when several of the org's accounts serve it, the person may pin one (`account`). A run never picks a model or account itself.
- **A model that goes away.** If the gateway refuses the model (its account removed, `revoked`, or no longer serving it), the run fails and background runs **pause** (`status: model_unavailable`): the run's inbox rows go back to `pending`, events and timers keep queueing, and the dispatcher sends one `normal` notice saying so with a link to the setting. Choosing a model resumes them, and the next run takes everything queued meanwhile. Runs never fall back to another model on their own. The home thread fails as any thread whose model is refused does (spec §14.9), until the person picks another. A `limited` account pauses runs the same way, until its reset (§6.7).
- **Threads it starts** don't inherit the assistant's model: they get the model the person named in their request or grant, else the project's default, as a thread started from the UI does. The assistant can pick another with `agent_models`, as a sub-agent's parent does (spec §14.16), when the person asked it to.

### 6.9 Privacy

An assistant is its person's alone. Its home thread and runs, notices, memory, timers, watches and grants are visible only to the person it acts as, though they sit in an org and a project:

- **Not even org admins.** Org owners and admins act as owners of every project in their org (spec §18.5), so their one-off projects are no exception today. A hand-written Cedar rule forbids reading or steering threads of kind `assistant_*`, and every `assistant` operation, to anyone but the thread's acting-as person; cluster admins are no exception either.
- **What the org sees.** Usage, which is the org's accounting (`inference.usage`, per thread as for every thread), and the audit records of what the assistant did (spec §18.7): operation, resource, decision, never message or memory content. A thread the assistant started or messaged in a shared project is visible there as any thread is, with `sent_by: assistant:<person>` on what it sent.
- **Leaving.** A person removed from the org loses the assistant with them: its rows are deleted, and its threads with their project.

## 7. Outbox

### 7.1 How a run ends

1. **`notify({title, body, urgency, links?})`**: tell the person. `urgency` is `low`, `normal` or `high`; `links` name threads, PRs and runs. At most 3 per run.
2. **Silence**: the run ends without notifying. This is the expected result of most check-ins. The prompt says so: start quiet, and earn attention.
3. **Waiting**: the run waits on an approval or a question (§6.4). The dispatcher makes a notice of it, `high`, without the agent calling `notify`.

### 7.2 Table

`assistant.outbox`: `(id, assistant_id, run_thread_id, kind, urgency, title, body, links, dedupe_key, created_at, deliver_after, read_at)` with `kind` `message`, `approval` or `question`, and a row per channel in `assistant.deliveries` (`pending` → `attempting` → `delivered` or `failed`). A delivery that was `attempting` when a node died is retried with "(sent again)", never silently twice, as Hermes's delivery ledger does.

### 7.3 Dispatcher

The same sweep, `SKIP LOCKED` over pending deliveries. For each notice it decides when and where:

| Urgency | When | Where |
|---|---|---|
| `high` | Now, quiet hours included unless the person turned that off (**D9**) | Assistant view, OS notification, push |
| Approvals, questions | Now, or when quiet hours end | Assistant view, OS notification, push |
| `normal` | Now, or when quiet hours end; at most 6 an hour, the rest held | Assistant view, OS notification |
| `low` | In the next morning brief | Assistant view only, in the brief |

**Channels:**

- **The assistant view** (§10): every notice, always. It's the record.
- **OS notifications** on the desktop app (spec §15.6), from a server-sent stream, `GET /v1/assistant/events`, rather than the UI's polling, so notices arrive with the window hidden.
- **Push** to the iOS app over APNs, the path spec §15.7 plans: the operator's APNs key first, our relay later, sent only a device token, a title and a link.
- **Nothing outside Anastro's own apps in v1** (**D10**). Email, Slack or SMS come later, once push shows how much people want from it.

Clicking a notice opens it in the assistant view with its run and links. Approvals and questions open the run thread's pending item, decided as any other (spec §14.6).

### 7.4 The home thread knows what it said

When the person next writes in the home thread, the notices sent since its last turn are added before their message, as a block the UI doesn't show twice. Runs get the last 20 notices in their snapshot (§5.2). The assistant can say "as I mentioned this morning" and doesn't repeat itself.

### 7.5 Feedback

Each notice has **Useful** and **Not useful** (with an optional reason). Feedback is an inbox row (`feedback`) the next run and the `dream` run read, so "don't tell me about dependabot PRs" becomes a line in `user.md`. Counts of notices sent, read and marked useful are kept per assistant: the measure for tuning how much it says.

## 8. What it watches

### 8.1 The person's threads

Threads acting as the person, in the projects added to the assistant (§6.2). Pi Durable keeps a thread's status in `pi.threads`; a trigger on its status changes writes `thread.status_changed` events (`{thread, project, acting_as, from, to, waiting_on}`) to `core.events`, which nothing emits today. The assistant gets:

- **waiting** on the person for longer than `[assistant] nudge_after` (30 minutes by default; the inbox row's `available_at` is set that far ahead and the row is dropped if the thread stopped waiting meanwhile);
- **failed**;
- **done** (idle after a run), batched (§3.3);
- `thread.pull_request_linked` and the rest of the `thread.*` events.

The assistant's own runs, and threads it started that the person hasn't opened, are included; its home thread is not.

### 8.2 GitHub

`github.*` events (spec §19.1, `github_deliveries` dedupe) about pull requests linked to the person's threads (`threads.pull_requests`), and review requests for the person's linked GitHub account: reviews, review comments, check runs and suites that fail, merges and closes. Webhooks need `api.public_hostname`; a cluster without one polls (spec §19.1), and polling emits the same events.

### 8.3 Connectors

On the `checkin` schedule, a run calls the person's connected MCP servers (spec §19.9) with their `readOnlyHint` tools only, guided by `instructions.md` ("watch Sentry for new issues in api-server"). There's no MCP standard for subscribing to changes from a server, so connectors are polled; how often is the main cost lever (**D3**).

### 8.4 Later

A per-assistant inbound webhook (a URL with a secret, events as `webhook` rows), calendar and mail through connectors, and other people's threads shared with the person.

## 9. Settings

`assistant.assistants`: `enabled`, `timezone`, `working_hours`, `quiet_hours`, `projects` (an opt-in list, §6.2), `model`, `effort`, `fast`, `run_model`, `run_effort`, `run_fast`, `review_model`, `account` (§6.8), `class_rules`, `tool_rules` (§6.3), `daily_budget`, `paused_until`, `active_run`, `home_thread_id`. Cluster defaults in `anastro.toml`:

```toml
[assistant]
enabled = true            # whether people may turn theirs on
batch_window = "30s"
nudge_after = "30m"
checkin_default = "4h"
daily_budget_default = "2M tokens"   # per assistant per day (D8)
max_timers = 50
```

## 10. API, UI and CLI

**API** (`x-roles: authenticated` for the person, `assistant` where noted):

| | |
|---|---|
| `GET`/`PATCH /v1/assistant?org=` | Settings, status (`idle`, `working`, `paused`, `over_budget`), the home thread |
| `POST /v1/assistant?org=` | Turn it on: creates the row, the home thread and the built-in timers |
| `DELETE /v1/assistant?org=` | Turn it off and delete its memory, timers, inbox and outbox; its threads stay, as any thread does until deleted |
| `GET /v1/assistant/runs` | Its runs: what woke each, status, notices |
| `GET`/`PUT`/`DELETE /v1/assistant/memory/{path}`, `GET …/memory/{path}/revisions` | Also `assistant` |
| `GET`/`POST`/`PATCH`/`DELETE /v1/assistant/timers[/{id}]` | Also `assistant` |
| `GET /v1/assistant/notices`, `POST …/{id}/read`, `POST …/{id}/feedback` | |
| `GET /v1/assistant/events` | SSE: notices, run status |

The person talks to it with the thread API on the home thread. Anastro's MCP server (spec §18.2) gets `assistant_message` and `assistant_notices`, so another agent on the person's device can ask the assistant things.

**UI.** An **Assistant** entry at the top of the sidebar, with a badge for unread notices:

- the home thread's chat, with notices inline by time, each with its links, its run and feedback;
- **Activity**: In progress, Waiting on you, Scheduled (timers), Done (runs), as dots arranges it;
- Settings → Assistant: on/off, hours, projects, model for chat, background runs and review (§6.8), what it may do by class and tool (§6.3), budget, schedules, memory (§5.5). The home thread's composer has the usual model picker too, which changes the same setting.

**CLI.** `anastroctl assistant on|off|status`, `assistant model [<model>] [--runs <model>] [--effort …] [--fast]`, `assistant say "<message>"` (and `--wait`), `assistant notices`, `assistant memory ls|cat|edit|rm`, `assistant timers ls|add|rm`, `assistant runs`.

## 11. Data

Migration 0097, schema `assistant`: `assistants`, `inbox`, `timers`, `watches`, `grants` (`id, assistant_id, actions, subjects, request, confirmed_at, expires_at, revoked_at`), `memory`, `memory_revisions`, `outbox`, `deliveries`, `feedback`; `threads.threads.kind` (`thread`, `assistant_home`, `assistant_run`); the trigger on `pi.threads` writing `thread.status_changed`. Deleting a user deletes their assistants with them.

## 12. Failure modes

| What fails | What happens |
|---|---|
| `apid` mid-claim | The transaction rolls back; another sweep claims the rows. A run started before the crash is found by its request ID |
| The sidecar mid-run | The run thread resumes elsewhere (spec §14.10); non-replayable calls get an interrupted result |
| The cluster down for hours | The events consumer catches up from its cursor; timers fire once for their latest slot within grace (§4.2) |
| A node mid-delivery | The delivery is retried once, marked as sent again (§7.2) |
| The person loses access to a project | Its events are dropped at claim time (§3.3); running threads in it pause as any thread does (spec §18.6) |
| A run loops (notifies, sets timers, wakes itself) | The per-run notify cap, the timer limits and the daily budget each stop it; a run started by a timer the same run set within 15 minutes is refused |
| The inference account is limited | Runs wait as threads do (`limit_recovery`); events keep queueing; the brief says it was paused |
| The chosen model is no longer served | Background runs pause until the person picks another; events keep queueing; one notice (§6.8) |

## 13. Decisions

| | Decision | Recommendation |
|---|---|---|
| **D1** | One assistant per person **per org**, or one per person across orgs | **Decided:** per org. Threads, accounts and connectors are org-scoped, and a personal org gets one automatically |
| **D2** | Background work in **fresh run threads**, or as turns on the one home thread | **Decided:** fresh run threads (§2): cheaper, isolates untrusted input, waiting doesn't block |
| **D3** | Connector check-in cadence, and whether it's on by default | **Decided:** opt-in; then every 4 h within working hours by default, on a schedule the person can change (§4.3) |
| **D4** | May the assistant edit `instructions.md`, or only propose | **Decided:** only propose, as an approval with a diff; it owns `user.md`, tasks and notes |
| **D5** | Which projects it reaches | **Decided:** an opt-in list, starting with the person's one-off project (§6.2) |
| **D6** | May it steer and message threads of other people the person can edit | **Decided:** yes, any thread the person could steer, marked `sent_by: assistant:<person>` (§6.2) |
| **D7** | What it may do when woken by an event or timer | **Decided:** dots-style. Proactive runs are read-only; follow-ups the person asked for carry a confirmed, scoped grant (§6.4) |
| **D8** | Budget unit: tokens, cost, or runs a day; which model and account | **Decided:** tokens a day per assistant. The person chooses any model the org serves (and effort, fast mode), with optional overrides for background runs and per schedule; an unavailable model pauses runs; threads it starts use the request's model, else the project's default (§6.8) |
| **D9** | Whether `high` notices break quiet hours | **Decided:** only `high` notices do, and the person can turn that off; approvals and questions wait until morning |
| **D10** | First out-of-app channel after push: email, Slack, or SMS | **Decided:** none in v1; revisit once push is in use |
| **D11** | Replace today's per-thread "finished/failed/approval" notifications with the assistant's, or keep both | **Decided:** keep both in v1; offer "let the assistant decide" once notices prove useful |
| **D12** | Name in the product: "assistant" or something else | **Decided:** Assistant |
| **D13** | Who can see an assistant's runs, notices and memory | **Decided:** only its person; the org sees usage and audit records (§6.9) |
| **D14** | On by default, or opt-in | **Decided:** each person opts in (§2) |
| **D15** | How the home thread is gated | **Decided:** an `assistant` access mode: action classes (act, review, ask), with a reviewer model on `review`, as Duet's auto mode and dots' auto-review do (§6.3) |

## 14. Phases

1. **Inbox, runs and memory.** `assistant` schema, home thread, the sweeper, `thread.status_changed` events and the events consumer, memory and its tools, `notify` into the assistant view only, the `assistant` role, and the `assistant` access mode with its classes (review classes ask until phase 2). Useful on its own: "three threads are waiting on you."
2. **Timers and auto-review.** Timer tools, the morning brief, follow-ups, quiet hours; the reviewer, its entries and its counts.
3. **GitHub, watches and grants.** PR and review events, watches, confirmed grants for follow-ups.
4. **Delivery.** The dispatcher, SSE to the desktop app, APNs to iOS, feedback.
5. **Connectors and dreaming.** Check-ins, the weekly curation run, budget enforcement in full.

Each phase gets `just kvm-e2e` coverage with the fake model (spec §16.3): an event wakes one run, a batch wakes one run, a timer fires once across an `apid` restart, a proactive run's write asks first, a revoked project's event is dropped.

## 15. Prototype

What's built (migrations 0102 to 0104), and where it differs from the design above:

- **Inbox and runs** (`crates/api/src/cluster/assistant.rs`): the sweep runs on every apid (events consumer, timers, run starts, pushes). The events consumer holds its cursor row `FOR UPDATE SKIP LOCKED` rather than running on the `schedd` leader. Instead of a safe watermark it advances to the newest committed event and reads the last 2,000 ids of the last ten minutes again each pass; every row an event makes is keyed by it, so reading again changes nothing, and an event a transaction commits late is still read unless it commits more than ten minutes or 2,000 events late.
- **Timers**: follow-ups and schedules (`every`, `daily`, `weekdays`, `weekly <day>`), the built-in `morning-brief`, `checkin` (off until turned on) and `dream`; quiet hours hold rows that aren't `high`, check-ins outside working hours are dropped, and missed slots are skipped past their grace.
- **Watches and grants** (`assistant_follow.rs`): watches on `thread:` and `pr:` subjects fire on thread status and GitHub events, skip the batching window, carry their note and grant, and cancel their deadline timer when they fire. A grant is requested from the home thread (`grant_request`) and **confirmed as a notice in the assistant view**, not as an approval card in the home thread.
- **Action classes and auto-review** (`assistant_gate.rs`): the sidecar asks `POST /v1/assistant/gate` before delegate calls and MCP calls of assistant threads (memory, timers, watches and notify are its own and aren't asked about). It answers act, ask or deny from the person's class and tool rules, what woke a run (proactive runs ask; a run woken only by granted rows has its granted actions reviewed against the grant), and the reviewer model, which fails closed to asking. Verdicts are kept in `assistant.reviews` and counted in Settings → Assistant, with **Shouldn't have** on approvals; an approved escalation counts as overruled, and "always allow" sets the tool to act. The reviewer is `review_model` or the org's default model, not the smallest one. Its verdict is an `anastro.auto-review` entry beside the call ("Approved by review", "Stopped by review"); **Undo** is offered for a thread a reviewed call started, and archives it. Nothing else it can call is undoable.
- **The `assistant` role**: assistant threads reach their person's threads through `/v1/assistant/*` endpoints (read, start, message and steer, marked `sent_by: assistant:<person>`) rather than by widening `person()`; runs may delegate only under a covering grant or once the person approved that call. Threads it starts get their own access mode as designed.
- **Memory**: as designed, with proposals to `instructions.md` that the person accepts or rejects as a diff (D4); `dream` runs can't notify. `notify` takes the memory files a notice relied on (`memory`), which must exist, and the notice links each to the Memory tab.
- **Budget and models**: the daily token budget counts the home thread and runs from `inference.usage` in the person's timezone, warns at 80% and stops background runs at 100% (timer rows dropped, events kept for tomorrow); the home thread follows `model`, `effort` and `fast` and a model picked in its composer becomes the setting; schedules may name a model; a run model the org no longer serves pauses runs (`model_unavailable`) with one notice until the person picks another. The person may pin one of the org's accounts (`account`): its chat, runs and reviewer use only that one, and a model it doesn't serve stops them (runs pause as `model_unavailable`) rather than moving to another account.
- **Delivery** (`assistant_delivery.rs`): `deliver_after` is set as a notice is written (quiet hours, D9, the hourly cap; `low` ones only in the brief); `high` notices, approvals and questions are pushed to the person's phones through `assistant.deliveries`, retried and marked as sent again; `GET /v1/assistant/events` streams notices and status, which the web and desktop apps show as OS notifications while away. The notices sent since the home thread's last turn are put before the person's next message there (§7.4).
- **GitHub**: reviews, comments, failing checks, merges and closes of PRs linked to the person's threads reach their assistant, and `pr:` watches.
- **Connectors**: the `checkin` run is told to use read-only MCP tools; its MCP calls go through the gate like any other.
- **Privacy**: thread resources carry `assistant_of`, and a cluster rule forbids every other user (org and cluster admins included) and every service account; the thread handlers check too.
- **Web**: the Assistant page (inbox with approvals, questions, grants and proposals decided in place; chat with suggested prompts and unseen notices; memory with history; timers, watches and grants) and Settings → Assistant (projects, hours, check-ins, models, budget, class rules, auto-review, pause, turn off).
- **CLI**: `anastroctl assistant on|off|status|model|say|notices|memory|timers|runs`.
- **End to end**: `nix/kvm-e2e/test-assistant.sh`, after the lane's thread checks, on its fake model: its chat answers; a finished thread wakes one run and two finishing together wake one between them; a follow-up that came due while `apid` was down fires once when it's back; a background run's write to its person's thread asks first and lands once approved; an event from a project taken off its list before it ran is dropped.

Everything §14 lists is built. A run can't set a follow-up less than 15 minutes away, which keeps it from waking itself in a loop (§12).
