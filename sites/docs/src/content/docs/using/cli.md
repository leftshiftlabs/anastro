---
title: The CLI
description: Install anastroctl, sign in a device, switch contexts and orgs, and make tokens for scripts and CI.
sidebar:
  order: 5
---

`anastroctl` does everything the web UI does, and more: it's how you sign in new devices, script
threads and machines, and open the UI as yourself. This page covers setting it up. Every command
and option is listed in the [CLI reference](/reference/cli/).

## Find a command

Start with the thing you're working on:

- `thread`, `machine`, `project` and `org` cover daily work.
- `account` manages your devices, browser sessions, passkeys, identities and API tokens.
- `inference`, `github` and `mcp` manage integrations.
- `cluster` manages the config repo, secrets bundle, database, backups and worker hosts.
- `node` shows node health, versions, services and logs.

Use `anastroctl <command> --help` to see its subcommands. For example,
`anastroctl account device --help` lists device actions. Operator options such as `-C` and
`--operator-key` appear in `cluster` and `node` help.

Commands use singular nouns and explicit verbs, such as `account device list` and
`inference token create`. Project commands take `--project <name-or-id>`; set
`ANASTRO_PROJECT` or the client context's `project` to avoid repeating it.

### Updating existing scripts

The old top-level account and operator commands have moved. Update scripts to use these paths:

| Previous command | Current command |
| --- | --- |
| `devices`, `sessions`, `passkeys`, `identities`, `tokens` | `account device`, `account session`, `account passkey`, `account identity`, `account token` |
| `apply`, `bootstrap`, `unseal`, `upgrade`, `backup`, `postgres`, `storage` | The same command under `cluster` |
| `secret identity`, `operator-key id` | `cluster key age`, `cluster key operator` |
| `secret init`, `secret set`, `secret ls`, `secret rm` | `cluster bundle init`, `cluster bundle set`, `cluster bundle list`, `cluster bundle delete` |
| `secret store` | `cluster secret` |
| `health`, `status`, `version` | `node status` |
| `bash`, `terminal`, `fs diff`, `fs cat`, `fs ls` | `machine exec`, `machine shell`, `machine diff`, `machine cat`, `machine ls` |
| `machine destroy` | `machine delete` |
| `inference add`, `inference token`, `inference tokens` | `inference account add`, `inference token create`, `inference token list` |
| `project members <project> list` | `project member list --project <project>` |
| `secrets bind <project>` | `project secret bind --project <project>` |
| `thread rename`, `thread pin`, `thread snooze` | `thread set --title`, `thread set --pinned`, `thread set --snooze` |

`node status` includes health, version, API health and git revision in one table. Scripts that read
its output should select the named columns. Thread deletion now uses `--delete-machines`.

## Install it

Build it from a clone of the repository, with a stable Rust toolchain:

```sh
git clone https://github.com/leftshiftlabs/anastro
cd anastro
cargo install --path crates/anastroctl
```

Or build it with Nix, which puts it in `./result-ctl/bin/anastroctl`:

```sh
nix build 'github:leftshiftlabs/anastro#default^ctl'
```

It runs on Linux and macOS.

## The client file

`anastroctl` finds your cluster through a client file, `~/.config/anastro/config.toml`. Your
operator gives you its contents: each **context** names a cluster's nodes by their pinned IDs.

```toml
current = "prod"

[contexts.prod]
nodes = [
  { name = "cp1", node_id = "<endpoint id>", relay = "https://relay-1.anastro.example.com", addrs = ["10.10.0.11:7444"] },
]
org       = "acme"                          # optional: the org commands act in
project   = "api"                           # optional: the default project
```

| Key | Meaning |
|---|---|
| `current` | The context used when you don't pass `--context` |
| `nodes` | Each node's `name`, its `node_id` (the key iroh checks), its `relay`, and optional direct `addrs` |
| `org` | The org commands act in when `--org` doesn't say |
| `project` | The project scoped commands use when neither `--project` nor `ANASTRO_PROJECT` says |

Everything else goes to the nodes directly over [iroh](https://iroh.computer), so it works from
anywhere the nodes' relays are reachable. Your device's key is created next to the client file, as
`device.key`, the first time you need it.

To use another file or context, pass `--anastroconfig <file>` or `--context <name>` (or set
`ANASTROCONFIG`, `ANASTRO_CONTEXT`).

## Sign in this device

With a link: an invite, a recovery link, or a sign-in link from one of your own devices
(`anastroctl account device link`):

```sh
anastroctl login --enroll 'anastro://enroll#…'
```

It redeems the link for this device's own key and adds the link's cluster to the client file. The
link's key never becomes a device, and the cluster never sees its secret half.

Without a link, on a device whose client file already names the cluster's nodes:

```sh
anastroctl login --name "work laptop"
```

It prints this device's join string, `anastro-device:<endpoint ID>?name=work%20laptop`, and waits.
Approve exactly that key from somewhere you're already signed in:

- on another device: `anastroctl account device approve '<join string>'`
- in the web UI: **Settings → Devices → Approve a device or browser**, pasting the join string

The approval shows the new device's name and short ID, which `login` prints too. Nothing reaches the
cluster before the key is approved, so there's no code anyone could answer for you. Once approved,
the device is one of yours:

```sh
anastroctl whoami          # who the cluster thinks this device is
anastroctl account device list
anastroctl account device revoke <device>   # by name or ID prefix
```

Your first device can be enrolled by [cluster bootstrap](/operate/install-nodes/#the-first-admin).
Native apps open the same links ([Apps](/using/apps/)).

## Open the web UI

```sh
anastroctl ui
```

opens the UI at a fresh `http://anastro-<random>.localhost:<port>` origin, signed in as this device. See [The web UI](/using/web-ui/).
To sign in a browser elsewhere by its code instead, and to see your signed-in browsers:

```sh
anastroctl account session approve <code>
anastroctl account session list
anastroctl account session revoke <id>
```

## Pick an org

Each command acts in one org. It's the first of:

1. `--org <name>` (or `ANASTRO_ORG`)
2. the context's `org` in the client file
3. your personal org

```sh
anastroctl org list                    # your orgs and your role; marks the current one
anastroctl --org acme project list     # projects and their IDs
```

Thread and machine commands accept a project's name or ID with `--project`, from `project list`.

## Tokens for scripts and CI

`anastroctl` signs in with a device key, which belongs on a person's computer. For scripts and CI,
make an **API token** and send it to the cluster's HTTPS API as `Authorization: Bearer <token>`:

```sh
anastroctl account token create --name ci --ttl 30d --project api --scope read
anastroctl account token list
anastroctl account token revoke <id>
```

| Option | Effect |
|---|---|
| `--ttl` | Required: how long it lasts (`12h`, `30d`), at most 90 days unless your operator changed it |
| `--project` | Only this project (repeat for more); default: everywhere you have access |
| `--scope` | Only this operation, by ID, or `read` for every read (repeat for more); default: everything you can do |
| `--service-account` | A [service account's](/using/teams/#service-accounts) token instead of yours |

The token is printed once. It acts as you (or the service account), narrowed to what you chose. It
can't create credentials or do sensitive actions such as approving devices.

```sh
curl -H "Authorization: Bearer $ANASTRO_TOKEN" \
  "https://anastro.example.com/v1/threads?project=<project-id>"
```

The cluster serves its API reference at `/api/docs` on the origin printed by `anastroctl ui`.
`anastroctl api get <path>` makes a raw `GET` as your device.

## Next

- [Threads](/using/threads/) and [Machines](/using/machines/): the commands you'll use most.
- [Inference](/using/inference/): a gateway token or proxy for your own agents.
