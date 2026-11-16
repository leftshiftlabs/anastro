---
title: Development setup
description: The repository layout, the dev shell, and running Anastro's services, UI and sites from a checkout.
sidebar:
  order: 1
---

This page gets you from a clone to a running local stack. For whole clusters, see
[Local clusters](/contributing/local-clusters/); for tests, [Testing](/contributing/testing/).

## The dev shell

Everything you need comes from the flake's dev shell:

```sh
nix develop            # or `direnv allow`: .envrc is `use flake`
```

It provides rustup (the toolchain comes from `rust-toolchain.toml`), `just`, `cargo-nextest`,
`sqlx-cli`, Node 24, pnpm, PostgreSQL 17, `oasdiff`, `cargo-zigbuild` and Zig (static Linux
builds for the dev clusters), `llvm-objcopy` and `vde_switch` (the VM cluster's network). It sets
`DATABASE_URL` to the local database in `.data/pg`.

Install the JavaScript dependencies once: the product UI, the agents sidecar and the sites are one
pnpm workspace, with one lockfile at the repo root.

```sh
pnpm install
```

## Develop against your own cluster

Run the UI from your checkout with HMR while API calls use your real cluster:

```sh
just dev personal
```

Replace `personal` with a context in your client file, or run `just dev` to use
`ANASTRO_CONTEXT` or the file's current context. Your device must already be
enrolled in that cluster. Use `anastroctl login` or
[approve its key](#approve-another-device-by-its-key).
The command builds the CLI from source, starts Vite,
and opens a single-use sign-in link. Open that link rather than Vite's private
port. Changes to React components and CSS update through HMR.

The page, API requests, terminals, and Vite's HMR socket share one authenticated
loopback origin. API calls travel over iroh as your enrolled device. They use
the cluster's real projects and machines, so actions in this UI change that
cluster. No local database or daemon is needed. Ctrl-C stops Vite and the proxy.

For the native app, install `tauri-cli` once, then run:

```sh
cargo install tauri-cli --locked
just dev-app personal
```

This opens **Anastro Dev**, with its own application identity so your installed
Anastro app can stay open. UI changes use HMR. Tauri watches the desktop Rust
code and the shared CLI and transport crates, rebuilding and restarting the
development app when they change. `ANASTRO_CONTEXT` also overrides the desktop
app's saved context at startup.

Both commands give Vite an available private port automatically. To keep the
browser proxy on a specific port or print its link without opening it:

```sh
just dev personal --listen 127.0.0.1:7482 --no-open
```

If you already have Vite running, the shared proxy is available directly:

```sh
cargo run -p anastroctl -- --context personal ui --dev-url http://127.0.0.1:5173
```

For a complete local install rather than a development session, `just cli`
rebuilds and installs the CLI in `~/.local/bin`, `just app` rebuilds and restarts
the macOS app in `~/Applications`, and `just local` does both.

### Build Anastro inside an Anastro machine

Put a checkout at `/workspace/anastro` in a running machine, enter its dev
shell, and run `pnpm install`. Then run this companion on your signed-in computer:

```sh
just dev-machine <machine> personal
```

For another checkout location:

```sh
just dev-machine <machine> personal /workspace/my-checkout
```

The companion starts Vite inside the machine and prints a loopback URL. Open
that URL in the machine's Browser tab, or ask the agent to open it with
`browser_open`. Edit the remote checkout in the outer Anastro session and the
inner UI updates through HMR. The outer session keeps running while you change
the inner UI.

Guests cannot reach the cluster's private network. The companion carries API
requests, streaming responses and WebSockets over the existing authenticated
terminal connection. It uses your computer's enrolled device, so the machine
can act as you while the companion runs. No device key or sign-in cookie goes
into the guest, and no firewall change or public port is needed.

Ctrl-C closes the development server and API connection. If the companion
disappears, the guest closes them after about 20 seconds without its heartbeat.

This workflow updates the UI against the cluster's deployed API. Rust API or
agent-sidecar changes still need their own local stack or a cluster deployment.
Viewing a machine's dev server directly in your computer's browser needs port
forwarding, which is not built yet; use the machine's Browser tab for now.

### Approve another device by its key

For a computer that can reach the cluster's nodes over iroh, print its key
there with `anastroctl account device id` (or run `anastroctl login`, which
prints a join string and waits). From a computer already signed in, approve it:

```sh
cargo run -p anastroctl -- --context personal account device approve <endpoint-id-or-join-string> --name anastro-dev
```

Add `--expires-in-days 1` for a temporary device. The private key stays on the
new computer. A computer without a client file for the cluster signs in with a
link instead: `anastroctl account device link` here, `anastroctl login --enroll
'<link>'` there.

## Run the services locally

Each recipe runs one service in the foreground; use a terminal per service.

| Command | What it runs |
| --- | --- |
| `just apid` | A local Postgres in `.data/pg` (socket only) and `apid` on `127.0.0.1:7443`, plain HTTP. The device ID in `.data/iroh/bootstrap-admin`, if present, becomes the first admin. |
| `just machined` | The node's iroh endpoint on `127.0.0.1:7444`: the node API, with `apid`'s API forwarded. Admits any peer (`--iroh-allow-any`). |
| `just schedd` | The scheduler and reconcilers against the local database: placement, idle spin-down, workspace GC. |
| `just web` | Vite on `http://localhost:5173`, proxying `/v1`, `/api` and `/healthz` to `apid` (set `ANASTRO_API` to point it elsewhere). |
| `just agents` | The agents sidecar on `127.0.0.1:7445`, reloading on change. |

With `just apid` running, the API reference is at http://127.0.0.1:7443/api/docs.

The database recipes: `just db-up` (start it, creating it if needed), `just db-down`,
`just db-reset` (delete and recreate it). Migrations live in `crates/db/migrations` and run when
`apid` starts.

To validate a config repo with the CLI from source:

```sh
cargo run -p anastroctl -- -C examples/prod validate
```

## Generated files

The OpenAPI documents, the Cedar policies and the config JSON Schema are generated from the Rust
code, and the TypeScript clients from the documents. After changing an API or a config type:

```sh
just codegen
```

That runs `cargo xtask codegen` (`api/openapi/{cluster,node,dwfs,maintenance}.json`,
`api/policies/*`, `schema/anastro.{config,node}.schema.json`), then the web UI's and the sidecar's
codegen (`web/src/api/cluster.d.ts`, `api/openapi/agents.json`,
`agents/src/anastrod/cluster.d.ts`). Commit the generated files with the change; CI fails on
drift.

The docs site's reference pages are generated too. After changing the CLI or the config, rebuild
`anastroctl` and regenerate them:

```sh
cargo build -p anastroctl
pnpm --filter @anastro/docs gen:cli
pnpm --filter @anastro/docs gen:config
```

## Before you push

```sh
just check
```

It runs what CI runs: `cargo fmt --check`, `clippy` with warnings as errors,
`cargo xtask codegen --check`, `cargo test --workspace` (against the local database), and the web
UI's and sidecar's typecheck and tests. `just fmt` formats the Rust code. The sites have their
own check: `pnpm check` at the repo root.

## The sites

The public sites are part of the pnpm workspace at the repo root (`pnpm-workspace.yaml`), with
`web/` and `agents/`:

| Directory | Site | Dev server |
| --- | --- | --- |
| `sites/docs` | These docs (Astro + Starlight), deployed to docs.anastro.dev | `pnpm dev:docs` |
| `sites/landing` | The landing page (Vite) | `pnpm dev:landing` |
| `sites/brand` | Shared brand assets: `tokens.css` and the mark, used by both | — |

`pnpm build` at the repo root builds every project, the sites with the UI and the sidecar;
`pnpm --filter './sites/*' build` builds the sites alone. Nix builds `web/` and `agents/` from the
same lockfile (`nix/web.nix`, `nix/agents.nix`), each fetching only its own dependencies.
Writing guidelines for the docs are in `sites/docs/STYLE.md`.

## Repository layout

```
crates/            the Rust workspace (below)
web/               the web UI: Vite, React 19, TanStack Router and Query, Tailwind v4
agents/            the Pi Durable sidecar (Node, Hono + zod-openapi)
api/openapi/       committed OpenAPI documents
api/policies/      Cedar schemas and policies generated from the documents' x-roles
schema/            JSON Schemas for anastro.toml and node files
examples/          config repos: prod (3 control-plane nodes) and single-node
docs/spec.md       the design spec
sites/             docs, landing page and brand assets
nix/
  package.nix      anastrod and anastroctl (anastroctl as a separate `ctl` output)
  web.nix          the web UI build that anastrod embeds
  agents.nix       the agents sidecar build
  secureboot-keys.nix  `nix run .#secureboot-keys -- <dir>`: Secure Boot and PCR keys
  secureboot-sign.nix  local signing of unsigned images without putting private keys in Nix
  modules/         the node image: anastro.nix (services), image.nix (disk image, UKI, installer, ISO), slim.nix
  cluster.nix      a config repo as one QEMU VM per node on a shared network
  clusters/        config repos for the VM clusters: single, ha
  tests/           NixOS VM tests: single, ha, iso
  dev/             the VM dev cluster's launcher, dev keys and VM additions
  guest/           the machines' guest image and kernel, and the KVM test lane
  kvm-e2e/         the KVM end-to-end lane and the Linux-only test runner
  kvm-cluster/     the KVM dev cluster
```

### Crates

| Crate | What it is |
| --- | --- |
| `anastrod` | The multi-call daemon. Roles: `apid`, `machined`, `schedd`, `secretd`, `keyd`, `opd`, `relay`, `hostagent`, `dwfsd`, each its own systemd unit. |
| `anastroctl` | The operator CLI: config, apply, unseal, cluster and node operations over iroh, and the user-facing commands. |
| `api` | The axum routers with utoipa annotations, the source of the OpenAPI documents and Cedar policies; the auth gate; and `machined`'s node logic (rendering services, upgrades, backups) under `src/node`. |
| `api-types` | Request and response types shared by the server and generated clients. |
| `config` | `anastro.toml` and `nodes/<name>.toml` types, merging, validation, apply diffs and the JSON Schema. |
| `db` | Postgres access shared by every role, and the migrations. |
| `iroh-transport` | HTTP/1.1 over iroh streams, forwarding to `apid`, enrolled-endpoint checks, and the relay server. |
| `secretd` | The cluster secret store: the KEK in memory, envelope encryption, a local socket. |
| `keyd` | The built-in DWFS key provider. |
| `scheduler` | `schedd`'s placement of machines on hosts, and the reconcilers behind it. |
| `hostagent` | Runs machines as Cloud Hypervisor microVMs on worker and converged nodes: network, disks, live moves, secrets and git credentials. |
| `guest` | `anastro-guest`, the agent (and PID 1) inside every microVM, serving commands and terminals over vsock. |
| `agent-proto` | Wire types between host agents, the control plane and the guest agent. |
| `fakehost` | An in-process host agent for deterministic tests of scheduling, exec routing and host failures. |
| `dwfs-engine` | The runner-side core of the workspace filesystem. |
| `dwfs-control` | The DWFS control plane: catalog, leases, head CAS, locations, lease tokens, GC, repacking, accounting. |
| `dwfs-frontends` | How a DWFS volume reaches the kernel: FUSE on Linux (exported into microVMs by `virtiofsd`), NFSv3 on macOS. |
| `dwfsd` | The DWFS runner on a Linux host, one per host. |
| `objstore` | Named object stores: clients, object layout, runners' lease-scoped credentials, presigned uploads, store checks and migration. |
| `inference` | Inference accounts and the gateway's provider side: credential sealing, gateway tokens, the Codex login, metering. |
| `integrations` | The GitHub App, the 1Password resolver (`opd`), connectors (remote MCP servers), and the encryption their credentials are kept under. |
| `agents-client` | The client for the agents sidecar, generated at build time from `api/openapi/agents.json`. |
| `telemetry` | Logging and tracing setup. |
| `xtask` | `cargo xtask codegen [--check]`. |
| `netwatch` | A vendored copy of netwatch 0.19.3 with one fix (a failed rebind is retried), patched in for iroh. Excluded from the workspace's lints and tests. |
