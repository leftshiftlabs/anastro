---
title: How it works
description: Threads, machines, workspaces and the cluster that runs them.
sidebar:
  order: 2
---

Anastro has two halves: what you work with (threads, machines and their files), and the cluster
that runs them. You can use the first without knowing much about the second.

## Threads

A **thread** is a conversation with an agent. You give it a task in the web UI or with
`anastroctl thread create`, and it works through tools: running commands, reading and editing
files, asking you questions, keeping a task list.

A thread starts with no compute. When it needs somewhere to work, it creates a machine, or
attaches one that already exists in the project. You can keep typing while it works to steer it,
and in **supervised** mode it stops to ask before running commands that need approval.

Threads live on the control plane, not on any one machine. If the node running a thread goes
down, another node picks it up where it left off.

## Machines

A **machine** is a sandbox: a Linux microVM under Cloud Hypervisor or a macOS VM on a dedicated
Apple Silicon Tart worker, with its own disk and its own
**workspace**, the files you and the agent work on. Machines belong to a project, and each is
attached to at most one thread at a time, so there is never more than one writer.

A machine runs only while something uses it. After 15 minutes without a command or terminal it
stops on its own, which frees its CPU and memory, and starts again the next time something uses
it, possibly on another compatible host. Linux environments can come from a Nix flake; macOS uses
a provisioned Tart image. Project defaults select environments and required worker capabilities.

## Snapshots, rollback and fork

After every command that changes files, Anastro takes a **snapshot** of the machine's workspace
and records it in the thread, beside the step that produced it. The thread's log therefore knows
what every machine's files looked like at every step.

That is what makes the history useful:

- **Roll back** a thread to an earlier turn, and each machine it used goes back to its files as
  of that turn. The abandoned turns stay as a side branch you can return to.
- **Fork** a thread at any turn to try something else. The fork gets copies of the machines as
  they were then; the original is untouched.
- **Restore** a machine you use directly to any snapshot in its history.

Rollback can't undo what left the cluster, such as a `git push` or a call to another service.

## The cluster

The cluster is one node, or three or five for high availability. Each node runs the same
**immutable OS image**, built with Nix: a verified, read-only system with Postgres, the API, the
scheduler and the agent runtime inside it. A node can also be a **worker** that runs machines; on
a small cluster every node does both.

You don't log in to nodes. You keep the cluster's configuration in a git repository, as an
`anastro.toml` file and one small file per node, and `anastroctl` signs it and applies it to
every node. Everything else (health, logs, upgrades, backups, replacing a node) goes through the
node's API with `anastroctl` too.

| Nodes | Database | Survives |
|---|---|---|
| 1 | Postgres on the node | Nothing: rely on backups |
| 3 | Postgres with two replicas (each commit waits for one), automatic failover | One node failing |
| 5 | As above, four replicas | Two nodes failing |

`anastroctl` reaches nodes over [iroh](https://iroh.computer), peer-to-peer QUIC connections
authenticated by key, so a cluster needs no public IP or open inbound port. `anastroctl ui` opens
the web UI in your browser through the same connection.

## Credentials

The control plane holds the credentials agents need, so machines don't have to:

- **Models.** You link a ChatGPT or Claude subscription, or an OpenAI or Anthropic API key to your org once.
  Threads call models through the cluster's gateway; the key never reaches a machine.
- **GitHub.** A GitHub App gives machines git tokens scoped to one repository that expire within
  the hour.
- **Secrets.** Project secrets come from 1Password and are injected into commands, terminals or
  excluded files. Changes to access and bindings invalidate running machines' secret caches.
  Agents can save new values through a helper without printing them.

## Next

- [Requirements](/start/requirements/): what you need to install a node.
- [Quickstart](/start/quickstart/): install a single node and start a thread.
