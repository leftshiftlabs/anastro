---
title: The web UI
description: Open the UI from a signed-in device, navigate its three panels, and learn the keyboard shortcuts.
sidebar:
  order: 1
---

Most day-to-day work happens in the web UI: starting and steering threads, approving commands,
inspecting diffs, and using terminals or the shared browser. See [Threads](/using/threads/) and
[Machines](/using/machines/) for the workflows themselves.

## Open the UI

Use the [desktop or iPhone app](/using/apps/), or launch the UI in your browser through
`anastroctl`. Browsers never authenticate on their own—every request travels through an enrolled
device over iroh.

```sh
anastroctl ui
```

This starts a local proxy on a fresh `http://anastro-<random>.localhost:<port>` origin and opens
your browser already signed in. Pass `--no-open` to print the URL instead, or `--listen` to choose
a loopback address with port `0`. Each sign-in link is single-use and bound to that exact origin.

Signing out ends that browser session; run `anastroctl ui` again to reopen it. Because the UI
proxies through your enrolled device, sensitive actions (like linking model accounts or approving
devices) work directly from it.

## Layout

The UI has three panels: the sidebar on the left, the conversation in the middle, and a tabbed
workspace panel on the right.

### Sidebar

- **Org menu:** create an org, switch orgs, or open org settings.
- **Projects:** expand to see threads, or hover for **New thread**, rename, and delete. Click
  **New project** to create one inline.
- **Threads:** grouped into shelves—**Pinned**, active threads by latest activity, **Working**,
  **Snoozed**, and a shared **Settled** shelf at the bottom. Rows show status badges when a thread
  needs you or has news (`Working`, `Waiting`, `Approval`, `Input`, `Failed`, `Woke`, `Done`). See
  [Organize your thread list](/using/threads/#organize-your-thread-list).
- **Search:** search thread titles and messages in the current project.
- **Machines, Fleet, and Settings:** project machines, all machines you can see, cluster hosts
  (for operators), and settings.

### Conversation

The center pane shows your messages, the agent's replies, and collapsible tool calls. The header
holds the breadcrumb and title (double-click to rename), **Retry** if a run stopped without an
answer, a chip for each attached machine, and **Attach** to connect an unattached machine.

Press `⌘J` to toggle the **terminal drawer** beneath the composer.

### Right panel

Click **+** (or press a tab's letter while no tab is open) to open tools for the thread and its
selected machine:

| Tab | Key | What it shows |
|---|---|---|
| Diff | `D` | Changes from one turn, or between any two snapshots |
| Files | `F` | Browse, search, and edit workspace files; view Markdown, CSV, HTML, images, and PDFs |
| Terminal | `T` | Standalone terminals on the machine |
| Browser | `B` | The machine's shared Chromium browser and DevTools ([The browser](/using/machines/#the-browser)) |
| Machine | `M` | Machine details, actions, package firewall refusals, and recent snapshots |
| Notes | `N` | Live-edited shared project notes |
| Pull request | `P` | Details, review form, timeline, and diff for one linked PR |
| Linked pull requests | `L` | Every PR linked to the thread, plus merge stack ordering |
| Side chat | `S` | A side question running alongside the thread ([Side chats](/using/threads/#side-chats)) |

Each thread remembers its open tabs, tab order, selected machine, and panel width.

**Project notes** are a single shared document per project, edited collaboratively in real time.
Agents can only read them if an editor toggles **Agents can read these notes** inside the tab.

### Settings

| Group | Pages |
|---|---|
| You | Account, Devices, API keys, Appearance, Interface, Notifications, Assistant, Defaults, Keybindings, Diff, Threads, Archived threads, Usage, About |
| Your org | General, Members, GitHub, Linear, Inference, Connectors, Secrets |

Press `/` or `⌘F` inside Settings to search. **Notifications** are off by default; turn them on
for desktop alerts when a background thread finishes, fails, or needs approval. **Interface →
Follow-ups** controls whether `↵` steers or queues while an agent is working.

Drafts and attachments are local browser storage keyed to your cluster and account (unlike shared
project notes). Signing out or switching accounts closes terminals and clears live state across
every open tab.

## Command palette

Press `⌘K` to open the command palette: run actions, jump to your 12 most recent threads, or
search across projects and threads in the org. Prefix with `>` to filter to actions only.

## Keyboard shortcuts

On Linux and Windows, use `Ctrl` in place of `⌘`. Most shortcuts can be customized in **Settings →
Keybindings** (saved per browser).

### Navigation

| Keys | Action |
|---|---|
| `⌘K` | Command palette |
| `⌘B` | Toggle sidebar |
| `⌘P` | Jump to a file on the thread's machine |
| `⌘⇧F` | Search inside the machine's files |
| `⌘U` | Open Usage |
| `F6`, `⇧F6` | Cycle focus between sidebar, conversation, and right panel |
| `j`, `k` | Next / previous thread in the list |
| `⌘⇧]`, `⌘⇧[` | Next / previous thread from anywhere |

### Threads

| Keys | Action |
|---|---|
| `⌘⇧O` | New thread |
| `⌘F` | Find in thread |
| `⌘⇧P` | Pin or unpin |
| `⌘⇧S` | Settle or un-settle |
| `⌘Z` | Undo the last settle, snooze, unpin, or discarded draft (within 5 seconds) |
| `⌘⇧C` | Copy a Markdown reference (`[title](link)`) |
| `⌘⇧B` | Thread details (changes, lineage, side chats, usage) |

### Composer

| Keys | Action |
|---|---|
| `↵` | Send—or steer while the agent is working |
| `⌘↵` | Queue for after the current run (swapped with `↵` if Follow-ups is set to Queue) |
| `⌥↵` | Interrupt the running command, then steer |
| `⌘⇧↵` | Send the first queued message immediately |
| `⌥↑` | Edit the last queued message (when caret is at the start) |
| `⌘⇧M` | Model picker |
| `⌘⇧E` | Effort and fast mode |
| `⌘⇧A` | Access mode |
| `⌘S` | Stash draft or restore stashed draft |
| `⌘⇧D` | Dictation (where supported by the browser) |

### Panel and terminal

| Keys | Action |
|---|---|
| `⌘⌥B` | Toggle right panel |
| `⌘D` | Toggle Diff tab |
| `⌘⇧J` | Toggle Browser tab |
| `⌘⌥N` | Toggle Project notes |
| `⌘⌥T` | Open a tab |
| `⌘⌥W` | Close current tab |
| `⌘⌥⇧T` | Reopen last closed tab |
| `⌘J` | Toggle terminal drawer |

Shortcuts that conflict with browser defaults (`⌘N`, `⌘W`, `⌘T`) add `⌥`. Some browsers still
intercept `⌘⇧[`, `⌘⇧]`, and `⌘⇧A`.

## Next

- [Threads](/using/threads/): start, steer, approve, roll back, and fork threads.
- [The CLI](/using/cli/): enroll a device and script workflows with `anastroctl`.
