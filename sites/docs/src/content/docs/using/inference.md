---
title: Inference
description: Link model accounts to your org, pick models and effort, watch usage, and use the gateway from your own tools.
sidebar:
  order: 7
---

Threads call models through the cluster's **inference gateway**, using the **inference accounts**
linked to your org: a ChatGPT or Claude plan, or an OpenAI or Anthropic API key. Accounts are linked once per
org, and every thread in the org can use them. Their credentials stay on the control plane; threads
and machines get short-lived tokens for the gateway instead.

## Account kinds

| Kind | `anastroctl inference account add` | What it is |
|---|---|---|
| ChatGPT (Codex) | `codex` | A ChatGPT plan, signed in the way the Codex CLI signs in: a link and a one-time code |
| Claude Code subscription | `claude` | A Claude plan through the official Claude Code runtime, using a token from `claude setup-token` |
| Antigravity | `antigravity` | A Google account's Antigravity plan through Antigravity's own agent: a Google sign-in, then a code to paste back |
| OpenAI API key | `openai` | An OpenAI key, or a key for another OpenAI-compatible API at its base URL |
| Anthropic API key | `anthropic` | An Anthropic key for Claude models, or a key for an Anthropic-compatible API |

Claude subscription requests run through Anthropic's Agent SDK and Claude Code. They draw from
your plan's usage limits. See [Anthropic's subscription guidance](https://support.claude.com/en/articles/15036540-use-the-claude-agent-sdk-with-your-claude-plan).

:::caution[ChatGPT plans]
Linking a ChatGPT plan uses the same unofficial path as the Codex CLI and other community tools. It
relies on a private OpenAI backend that has changed without notice. Those tools describe it as for
personal use. In a personal org that's what it is; in a shared org, everyone in the org draws on
that plan, which is the org's decision to make.
:::

Antigravity requests run through `agy`, Google's official Antigravity agent, which ships with the agents sidecar.
T3 Code runs the same agent, with the same Google sign-in. Each thread keeps one Antigravity session, and the
agent works through Anastro's tools and approvals. Anastro refuses the agent's own file, terminal and browser
tools, because they would run on the control plane instead of your machine. Google decides which models your
plan offers and their limits. Some plans add Claude and GPT models to Gemini. See [Antigravity's plans](https://antigravity.google/docs/plans).

## Link an account

Org owners and admins link accounts. In the web UI, open **Settings → Inference** and add one:

- **ChatGPT (Codex)** shows a link and a one-time code. Open the link on any device signed in to
  ChatGPT and enter the code within 15 minutes. If the code is never accepted, turn on device code
  sign-in in ChatGPT's **Settings → Security** (a workspace admin may have to allow it).
- **OpenAI API key** and **Anthropic API key** take the key, and an optional **Base URL** for a
  compatible API (`https://` only).
- **Antigravity** shows a Google sign-in link. Open it on any device and sign in with the Google account to
  use. Antigravity's page then shows a code. Paste it, or the page's whole address, into the dialog within
  15 minutes. The code works once, for that sign-in only. If Google says the account has no eligible plan,
  check its [Antigravity plan](https://antigravity.google/docs/plans).
- **Claude Code subscription** takes the token printed by `claude setup-token` after you sign in
  on your computer. The cluster stores it encrypted and uses it only with Claude Code. Generate
  another token and re-authenticate the account when it expires. The cluster needs the agents
  sidecar, which ships the matching Claude Code executable.

From the CLI, which works the same over SSH:

```sh
anastroctl inference account add codex --label "Team Pro"
anastroctl inference account add claude --label "My Claude" # prompts for the setup token
anastroctl inference account add antigravity               # prints the Google link, then asks for the code
anastroctl inference account add anthropic                 # reads the key from stdin or a prompt
anastroctl inference account add openai --base-url https://llm.example.com/v1 --label "Internal"
```

To move an existing Codex CLI login into the org instead:

```sh
anastroctl inference account import codex --clear-local
```

Refresh tokens rotate, so the login is moved, not shared: afterwards the local Codex CLI has to sign
in again. `--clear-local` deletes `~/.codex/auth.json` so the two can't clash.

## Manage accounts

```sh
anastroctl inference account list              # status, plan, limits, last refresh
anastroctl inference account test <id>         # a tiny streamed request (--model to pick one)
anastroctl inference account default <id>      # the org's default for new threads
anastroctl inference account set <id> --label "Team Pro" --budget 2000000
anastroctl inference account reauth <id>       # new credentials; same account, threads carry on
anastroctl inference account delete <id>
```

The UI has the same actions on each account: **Re-authenticate**, **Test**, **Set default** and
**Remove**. The org's first account is its default.

| Status | Meaning |
|---|---|
| `active` | Working |
| `needs_reauth` | Its sign-in or key stopped working; re-authenticate it |
| `limited` | The provider's usage limit was reached; requests resume after its reset time |
| `revoked` | Removed; kept only so past usage still names it |

`--budget` is a daily token budget for the account (per UTC day); once it's spent, requests are
refused until the next day. `--budget 0` removes it.

## Pick a model

The composer's model picker (`⌘⇧M`) lists the models each account offers; star the ones you use.
Beside it, `⌘⇧E` sets the effort and fast mode, for models that have them. Both apply from your next
message and stay with the thread until you change them. **Settings → Defaults** sets the model new
threads start with; otherwise they get the default account's model.

Switching model accounts or provider protocols creates a context handoff, so the new model can
continue with the thread's decisions and progress. See [Switch models](/using/threads/#switch-models-and-recover-from-usage-limits).

## Usage

**Settings → Usage** (`⌘U`) shows tokens and requests over the last day, week, 30 or 90 days, by
account, by day and by model. Org owners and admins can switch to everyone's usage. The gateway
records tokens, not prices. A thread paused by a provider limit can **Resume at reset** or
**Snooze until reset**. These choices are stored on the control plane and work with the browser
closed. Without a reported reset time, retry manually or choose another model account.

```sh
anastroctl inference usage --since 2026-11-01T00:00:00Z
anastroctl inference usage --all       # everyone's in the org (owners and admins)
```

## Use the gateway from your own tools

To point an agent on your own computer (Pi, an OpenAI or Anthropic SDK) at your org's accounts, run
the local proxy. It forwards to the gateway as your signed-in device. Each run creates a fresh API
credential in a private temporary file and prints that file's path. Read the file into the SDK's API
key setting; the proxy removes it when it stops. `--credential-file <new-path>` gives automation a
predictable handoff path without putting the credential in a URL or command line.

```sh
anastroctl inference proxy             # listens on 127.0.0.1:4141
```

| Provider | Base URL | API key |
|---|---|---|
| OpenAI-compatible | `http://127.0.0.1:4141/v1/inference` | contents of the credential file |
| Anthropic | `http://127.0.0.1:4141/v1/inference/anthropic` | contents of the credential file |

Where the proxy won't do, make a personal gateway token and use it as the API key against the
cluster's HTTPS address (`https://<cluster>/v1/inference`):

```sh
anastroctl inference token create --ttl 12h --model gpt-5
anastroctl inference token list
anastroctl inference token revoke <id>
```

## Agents inside machines

A project can let programs inside its machines use the gateway too, for an agent you run in a
terminal. A project owner turns it on under **Agents in machines** in the project's settings (its menu in the
sidebar → **Project settings**), or:

```sh
anastroctl project set --project <project> --machine-tokens true
```

Your operator has to allow it for the cluster as well. Each machine then gets `OPENAI_BASE_URL`,
`OPENAI_API_KEY`, `ANTHROPIC_BASE_URL` and `ANTHROPIC_API_KEY` in every command and terminal. The
token works only from inside that machine, and its usage is recorded on the machine.

:::note[Not yet]
Bedrock and Vertex accounts, falling back to a paid account when a plan hits its limit, and budgets
per thread.
:::

## Next

- [GitHub](/using/github/): give machines access to your repositories.
- The full design: [Inference](https://github.com/leftshiftlabs/anastro/blob/main/docs/spec.md#17-inference) in the spec.
