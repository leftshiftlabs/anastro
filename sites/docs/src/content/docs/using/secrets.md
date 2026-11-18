---
title: Secrets
description: Give machines secrets from 1Password, approve their use, and let agents save new secrets without the model seeing them.
sidebar:
  order: 9
---

Project secrets (API keys, `.env` files) come from **1Password**. Your repository declares what it
needs in `.dwfs.toml`, the project binds each name to a 1Password item, and machines get the values
each time they start. Values are scrubbed from command output before the agent, the log or the UI
see them, and they're never in a snapshot.

## Connect 1Password

An org owner or admin connects a 1Password **service account**, which can read only the vaults you
give it. Service accounts can't read personal vaults, so make a vault for Anastro and put in it what
agents may use. Make the service account in the **Developer** section of 1Password.com (Teams and Business
accounts have service accounts), giving it that vault, or with the `op` CLI as below.
Your cluster's operator has to have [turned 1Password on](/operate/secrets/#1password).

In **Settings → Secrets**, **Connect 1Password** takes the service account's token (from a device, never an
API token), then shows the vaults the token can see: tick the ones the org may use and
pick the **write vault** agents save to. **Vaults** on a connection changes them later. Anyone in the
org can connect a personal one, for their own threads and machines. From a terminal:

```sh
op service-account create "Anastro acme" --vault "Anastro acme:read_items,write_items" \
  | anastroctl org 1password connect --vault "Anastro acme" --write-vault "Anastro acme"
```

Piping the token keeps it off your screen; without a pipe, `org 1password connect` prompts for it.
`write_items` and `--write-vault` are only needed if agents may [save secrets](#agents-saving-secrets).

| Option | Effect |
|---|---|
| `--vault` | The vaults the org may use (repeat); default: every vault the token sees |
| `--write-vault` | Where agents save new secrets |
| `--personal` | A connection only for your own threads and machines, instead of the org's |

```sh
anastroctl org 1password list
anastroctl org 1password set <id> --vault "Anastro acme" --write-vault "Anastro acme"
anastroctl org 1password delete <id>     # its bindings go, and machines lose those secrets
```

:::note[Not yet]
Reminders before a service account token expires.
:::

## Declare what the code needs

In `.dwfs.toml` at the workspace root:

```toml
[[secret]]
name = "STRIPE_KEY"     # an environment variable with this name
env  = "STRIPE_KEY"

[[secret]]
name = "app-env"
path = ".env"           # a file in the workspace, never snapshotted
mode = "0600"
```

## Bind secrets to a project

A project owner binds each name to a field of a 1Password item. In the project's settings (its
menu in the sidebar → **Project settings**), **Bind secret** under **Secrets** (or **Bind** beside a name a machine asked for) lets you pick a vault, an
item and one of its fields, by name; values are never shown. From a terminal, browse names and
references to find it:

```sh
anastroctl org 1password items <connection> "Anastro acme"
anastroctl org 1password fields <connection> "Anastro acme" "Stripe test"
anastroctl project secret bind --project api STRIPE_KEY "op://Anastro acme/Stripe test/credential" --approval first-use
anastroctl project secret list --project api       # bindings, when each was last read, and names still unbound
anastroctl project secret unbind --project api STRIPE_KEY
```

`project secret list` and the project's settings also show names a machine asked for that nothing is bound
to ("this project needs …"). A machine also gets every binding in its project that its
`.dwfs.toml` doesn't declare, as an environment variable of that name.

| `--approval` | A project editor approves |
|---|---|
| `none` (default) | Never |
| `first-use` | The first time each machine needs it |
| `every-use` | Each time a machine boots and needs it |

## Approve a machine's use

Machines waiting for approval show in the project's settings, with **Approve** and **Deny**. From
the CLI:

```sh
anastroctl project secret approvals --project api
anastroctl project secret approve --project api <approval>
anastroctl project secret approve --project api <approval> --deny
```

Only people with the editor role can approve; an agent never can.

## How secrets reach a machine

- Each time a machine starts, its host asks the control plane for the machine's secrets, as the
  person the machine acts for. 1Password is read once per boot; changes to bindings, approvals or
  membership are picked up within about 30 seconds.
- **Env secrets** are added to every command and terminal the machine runs. They aren't written to
  any file.
- **File secrets** are written into the workspace with their mode, kept out of snapshots, and
  removed when the machine stops.
- A value you rotate in 1Password reaches a machine at its next start. A machine whose person loses
  access to the project loses its secrets at the next check.

### Output scrubbing

Before command output reaches the agent, the thread's log or the UI, every secret value is replaced
with `[secret:NAME]`, including its base64 and URL-encoded forms and each line of a multi-line value.
Terminal output is scrubbed as it streams, so a value split across two reads can slip through
there. Values shorter than 6 characters aren't scrubbed.

## Agents saving secrets

Agents sometimes create secrets, such as a restricted API key. `anastro-secret`, in every machine,
saves one to the org's write vault without the value appearing in any output:

```sh
stripe api_keys create --restricted ... --format json | jq -r .secret \
  | anastro-secret save STRIPE_RESTRICTED_KEY --kind api-credential --host api.stripe.com --bind
# saved STRIPE_RESTRICTED_KEY → op://Anastro acme/api · STRIPE_RESTRICTED_KEY/credential (pending approval)
```

| Option | Effect |
|---|---|
| `--kind` | `api-credential`, `password`, `secure-note` or `document` |
| `--host` | The host the secret is for, shown to the approver |
| `--bind` | Also bind the name in the project, so later machines get it |
| `--replace` | Replace an item an earlier save created for this project; always needs approval |
| `--from-file`, `--from-env` | Read the value from a file or a variable instead of stdin |

The value is scrubbed from the machine's output from that moment. The new item is titled
`<project> · <NAME>` and tagged with the project, machine and thread.

Whether agents may save, and whether each save needs approval (the default), is a project setting:
**Agents save secrets** under **Secrets** in the project's settings, where saves waiting for approval
show with the command that made them and **Save to 1Password**, **Change** (to save it under another
name or into another vault) or **Reject**. Or:

```sh
anastroctl project set --project api --allow-save true --save-approval always
anastroctl project secret saves --project api                       # name, kind, host, vault, command; never the value
anastroctl project secret approve-save --project api <save>
anastroctl project secret approve-save --project api <save> --name STRIPE_KEY_RO --vault "Anastro acme"
anastroctl project secret approve-save --project api <save> --reject
```

Rolling a thread back doesn't delete what it saved.

:::note[Not yet]
A `secret_save` tool for the agent: it uses `anastro-secret` in a command.
:::

## Next

- [Connectors](/using/connectors/): tools from Linear, Sentry and other MCP servers.
- The full design: [Secrets come from 1Password](https://github.com/leftshiftlabs/anastro/blob/main/docs/spec.md#194-secrets-come-from-1password) in the spec.
