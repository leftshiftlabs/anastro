---
title: The web UI
description: Sign in, find your way around the three panels, and the keyboard shortcuts that exist today.
sidebar:
  order: 1
---

The web UI is where most work with agents happens: you start threads, watch and steer them, approve
what they ask for, and look at the files their machines changed. This page covers signing in, the
layout, and the keyboard shortcuts. [Threads](/using/threads/) and [Machines](/using/machines/) cover
what you do there.

## Open the UI

Use the browser, or the [desktop and iPhone apps](/using/apps/). In a browser, there are two ways in:

- **From `anastroctl`.** On a device that's signed in ([The CLI](/using/cli/)), run:

  ```sh
  anastroctl ui
  ```

  It forwards the cluster's API to a fresh `http://anastro-<random>.localhost:<port>` origin and opens your browser there, already
  signed in as you. `--no-open` prints the link instead, and `--listen` picks a loopback interface
  with port 0. The
  sign-in link is single-use, and its HTTP credential is bound to that exact browser origin.
  Each launch changes both the hostname and port.

- **At your cluster's address.** If your operator has put the UI behind an HTTPS address, open it
  and sign in there.

## Sign in

The sign-in page offers whichever methods your cluster has turned on:

| Method | Button | Notes |
|---|---|---|
| Passkey | **Sign in with a passkey** | Add one first, from a signed-in browser (below). |
| Identity provider (OIDC) | **Continue with** *provider* | Google, GitHub, Okta, Entra and others, as your operator configured them. |
| Cloudflare Access | **Continue with Cloudflare Access** | Only when the UI sits behind Access. Tried by itself when it does. |
| A code | Always shown | The page shows a code; a signed-in device approves it. |

To approve a code from a device where you're already signed in, run:

```sh
anastroctl account session approve <code>
```

or, in another signed-in browser, open **Settings → Devices & sessions → Approve a device or browser**
and enter it. Codes expire after 10 minutes.

### Add a passkey

Open **Settings → Account → Passkeys → Add a passkey**. A passkey added through the local UI uses the `localhost` relying party, even though the
proxy's hostname and port change at each launch. It remains usable after a proxy restart.
A passkey added at your cluster's HTTPS address belongs to that hostname instead; add one
at each address if you use both. The CLI and native apps also authenticate with their device key.

A browser session lasts until it's been unused for 2 hours, and at most 7 days (your operator can
change both). Sensitive actions, such as linking an inference account or approving a device, ask you
to **Confirm it's you** with a passkey or your identity provider if you haven't in the last few
minutes.

## Layout

The UI has three panels: the sidebar on the left, the conversation in the middle, and a tabbed panel
on the right.

### Sidebar

- **Org menu**, to create an org, switch orgs and open org settings.
- **Projects**, each with its threads. Hover a project for **New thread**, rename and delete. New
  projects are created inline with **New project**.
- **Threads**, sorted into shelves: your pinned threads, then active ones by latest activity, then
  **Working** and **Snoozed**. **Settled** threads share one shelf at the bottom of the sidebar. A row shows a status when it needs you or has news
  (Working, Waiting, Approval, Input, Failed, Woke, Done). See
  [Organize your thread list](/using/threads/#organize-your-thread-list).
- **Search**, over thread titles and messages in the open project.
- **Machines** for the open project, and links to **Machines** (every machine you can see),
  **Fleet** (the cluster's hosts, for operators) and **Settings**.

### Conversation

The middle panel shows the thread: your messages, the agent's answers, and each tool call as a row
you can open. The header has the thread's breadcrumb and title (double-click to rename), **Retry**
when a run ended without an answer, a chip for each attached machine, and **Attach** to hand the
thread an unattached machine. The composer is at the bottom.

Under the conversation is the **terminal drawer** (`⌘J`), a shell on one of the thread's machines.

### Right panel

The right panel shows tabs about the selected machine and the thread. Open one with **+**, or press
its letter while no tab is open.

| Tab | Letter | What it shows |
|---|---|---|
| Diff | `D` | A turn's changes, or the workspace's between two snapshots |
| Files | `F` | The workspace at a snapshot; text files can be edited and saved, images open in a gallery |
| Terminal | `T` | Terminals of its own on the machine |
| Browser | `B` | The machine's browser, which you and the agent share ([The browser](/using/machines/#the-browser)) |
| Machine | `M` | The machine's details, actions and recent snapshots |
| Notes | `N` | The project's shared notes |
| Pull request | `P` | One pull request linked to the thread |
| Linked pull requests | `L` | Every pull request linked to the thread |
| Side chat | `S` | A side question beside the thread ([Side chats](/using/threads/#side-chats)) |

Each thread remembers its own tabs, their order, the machine shown and the panel's width.

**Project notes** are one shared document per project, edited live by everyone who has it open.
Agents can read them only after an editor turns on **Agents can read these notes** in the tab.

### Settings

| Group | Pages |
|---|---|
| You | Account, Devices & sessions, API tokens, Appearance, Interface, Notifications, Defaults, Keybindings, Diff, Threads, Archived threads, Usage, About |
| Your org | General, Members, GitHub, Inference, MCP servers, Secrets |

Settings has its own search (`/` or `⌘F` on a settings page). **Notifications** are off by default;
turn them on to hear when a thread finishes, fails, or needs your approval or an answer while the tab
is in the background. **Interface → Follow-ups** chooses whether `↵` steers or queues while the agent
works.

Drafts and attachments are stored by cluster and authenticated account. Signing out or changing
accounts closes terminals and clears the previous account's live state, including in other open
tabs. Drafts are local browser data, not shared project notes.

## Command palette

`⌘K` opens the command palette: actions (new thread, find in thread, go to file, search project
contents, toggle the right panel, change appearance, open settings and more), your 12 newest threads,
and a search across the org's projects and threads. Type `>` to list only actions.

## Keyboard shortcuts

`⌘` means Ctrl on Linux and Windows. You can change most of these in **Settings → Keybindings**; your
changes are kept in that browser.

### Navigation

| Keys | Action |
|---|---|
| `⌘K` | Command palette |
| `⌘B` | Hide or show the sidebar |
| `⌘P` | Go to a file on the thread's machine |
| `⌘⇧F` | Search the machine's files |
| `⌘U` | Usage |
| `F6`, `⇧F6` | Move focus between the sidebar, the chat and the right panel |
| `j`, `k` | Next and previous thread in the list |
| `⌘⇧]`, `⌘⇧[` | Next and previous thread, from anywhere |

### Threads

| Keys | Action |
|---|---|
| `⌘⇧O` | New thread |
| `⌘F` | Find in the thread |
| `⌘⇧P` | Pin or unpin |
| `⌘⇧S` | Settle or un-settle |
| `⌘Z` | Undo the last settle, snooze, unpin or discarded draft (for 5 seconds) |
| `⌘⇧C` | Copy the thread's reference, `[title](link)` |
| `⌘⇧B` | Thread details: changes, lineage, side chats, usage |

### Composer

| Keys | Action |
|---|---|
| `↵` | Send; while the agent works, steer it |
| `⌘↵` | Queue the message for after the current work (or steer, if your follow-up setting is Queue) |
| `⌥↵` | Interrupt the running command, then steer |
| `⌘⇧↵` | Send the first queued message now |
| `⌥↑` | Edit the last queued message (with the caret at the start) |
| `⌘⇧M` | Model picker |
| `⌘⇧E` | Effort and fast mode |
| `⌘⇧A` | Access mode |
| `⌘S` | Stash the draft, or bring a stashed one back |
| `⌘⇧D` | Dictation, where the browser supports speech recognition |

### Panel and terminal

| Keys | Action |
|---|---|
| `⌘⌥B` | Hide or show the right panel |
| `⌘D` | Toggle the Diff tab |
| `⌘⇧J` | Toggle the Browser tab |
| `⌘⌥N` | Toggle project notes |
| `⌘⌥T` | Open a tab |
| `⌘⌥W` | Close the tab |
| `⌘⌥⇧T` | Reopen the last closed tab |
| `⌘J` | Hide or show the terminal drawer |

Shortcuts that would clash with the browser's own (`⌘N`, `⌘W`, `⌘T`) take `⌥` as well. Some browsers
keep `⌘⇧[`, `⌘⇧]` and `⌘⇧A` for themselves.

## Next

- [Threads](/using/threads/): start one, steer it, roll it back.
- [The CLI](/using/cli/): sign in a device and use `anastroctl`.
