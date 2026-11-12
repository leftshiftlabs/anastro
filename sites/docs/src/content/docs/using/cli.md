---
title: The CLI
description: Install anastroctl, sign in a device, switch contexts and orgs, and make tokens for scripts and CI.
sidebar:
  order: 5
---

`anastroctl` does everything the web UI does, and more: it's how you sign in new devices, script
threads and machines, and open the UI as yourself. This page covers setting it up. Every command
and option is listed in the [CLI reference](/reference/cli/).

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
https_api = "https://anastro.example.com"   # needed to sign in a new device
org       = "acme"                          # optional: the org commands act in
```

| Key | Meaning |
|---|---|
| `current` | The context used when you don't pass `--context` |
| `nodes` | Each node's `name`, its `node_id` (the key iroh checks), its `relay`, and optional direct `addrs` |
| `https_api` | The cluster's HTTPS address. `anastroctl login` goes through it, since a device that isn't signed in yet can't reach nodes; it must be `https://` (plain `http://` only to localhost) |
| `org` | The org commands act in when `--org` doesn't say |

Everything else goes to the nodes directly over [iroh](https://iroh.computer), so it works from
anywhere the nodes' relays are reachable. Your device's key is created next to the client file, as
`device.key`, the first time you need it.

To use another file or context, pass `--anastroconfig <file>` or `--context <name>` (or set
`ANASTROCONFIG`, `ANASTRO_CONTEXT`).

## Sign in this device

```sh
anastroctl login --name "work laptop"
```

It prints a code and waits. Approve it from somewhere you're already signed in:

- on another device: `anastroctl devices approve <code>`
- in the web UI: **Settings → Devices & sessions → Approve a device or browser**

The approval shows the new device's name and a short ID, which `login` prints too: check they match
before you approve. Codes expire after 10 minutes. Once approved, the device is one of yours:

```sh
anastroctl whoami          # who the cluster thinks this device is
anastroctl devices list
anastroctl devices revoke <device>   # by name or ID prefix
```

Your first device comes from your operator or an invite ([Teams](/using/teams/)).

## Open the web UI

```sh
anastroctl ui
```

opens the UI at `http://localhost:7480`, signed in as this device. See [The web UI](/using/web-ui/).
To sign in a browser elsewhere by its code instead, and to see your signed-in browsers:

```sh
anastroctl sessions approve <code>
anastroctl sessions list
anastroctl sessions revoke <id>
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

Thread and machine commands take a project's ID (`--project <project-id>`), from `project list`.

## Tokens for scripts and CI

`anastroctl` signs in with a device key, which belongs on a person's computer. For scripts and CI,
make an **API token** and send it to the cluster's HTTPS API as `Authorization: Bearer <token>`:

```sh
anastroctl tokens create --name ci --ttl 30d --project api --scope read
anastroctl tokens list
anastroctl tokens revoke <id>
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

The cluster serves its API reference at `/api/docs`, for example `http://localhost:7480/api/docs`
while `anastroctl ui` runs. `anastroctl api get <path>` makes a raw `GET` as your device.

## Next

- [Threads](/using/threads/) and [Machines](/using/machines/): the commands you'll use most.
- [Inference](/using/inference/): a gateway token or proxy for your own agents.
