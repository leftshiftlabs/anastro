# Anastro

Coding agents on hardware you own.

Anastro turns your servers into a cluster where coding agents work inside isolated machines. You
talk to agents in **threads**—conversations you can steer mid-run, approve commands in, roll back,
or fork. Every command that changes files snapshots the machine's workspace, so rewinding a thread
rewinds its files too.

The cluster runs itself. Every node boots the same signed, read-only OS image with Postgres, the
scheduler, and the agent runtime built in. You keep the cluster config in git, and `anastroctl`
signs and applies it. There is no SSH and nothing to install by hand.

> **Status:** Early and under active development. Signed installer ISOs and upgrades for each
> version are on [GitHub Releases](https://github.com/leftshiftlabs/anastro/releases).

## What you get

- **Steerable, rewindable threads.** Guide an agent while it works, approve commands in supervised
  mode, roll back or fork with full file history, open side chats, or delegate to sub-agents.
  Switch model accounts mid-thread with a context handoff, or schedule a rate-limited thread to
  resume when its quota resets.
- **Isolated machines.** Linux microVMs under Cloud Hypervisor. Projects can set default
  environments and required worker capabilities, and dedicated workers can pass through exclusive
  GPUs or USB controllers over VFIO.
- **A shared workspace.** Built-in terminals, in-place file editing, diffs, a shared machine browser
  with DevTools, interactive HTML previews in chat, and native apps for macOS, Linux, Windows, and
  iPhone.
- **Snapshotted workspaces.** Every file change is saved as encrypted packs on S3, R2, Garage on
  your own storage nodes, or the node's local disk. Pin snapshots, mount them read-only on your
  workstation, or take over a stopped machine's workspace for local editing.
- **GitHub workflows.** Short-lived, repo-scoped credentials for `git` and `gh`, signed API
  commits, PR reviews and comments, and ordered PR stacks.
- **Two-way MCP.** Connectors give threads tools, resources, and prompts from remote MCP servers
  with per-user auth; `anastroctl mcp serve` exposes Anastro itself to local MCP clients.
- **Self-managing clusters.** 1, 3, or 5 control-plane nodes, built-in Postgres with automatic
  failover, encrypted backups with point-in-time restore, and A/B upgrades that roll back if a node
  fails to come up healthy.
- **Credentials stay on the control plane.** Link ChatGPT, Claude, or Antigravity plans—or OpenAI
  and Anthropic API keys—once per org. Machines get hour-long GitHub tokens and 1Password project
  secrets, never your model provider keys.
- **Verified from first boot.** dm-verity-checked OS image, Secure Boot, a TPM-sealed data
  partition, signed configs and releases, and key-authenticated [iroh](https://iroh.computer)
  connections with no public IP or inbound TCP port.

Idle machines stop automatically to free compute, and compatible machines can live-migrate between
hosts. GPU/USB passthrough and some live storage paths still have hardware tests left to run—see [known limitations](https://docs.anastro.dev/reference/limitations/).

## Get started

You need an x86_64 or aarch64 machine with UEFI and a TPM 2.0 (a VM works fine), plus Nix on your
workstation. Follow the [quickstart](https://docs.anastro.dev/start/quickstart/) for the full
walkthrough, or spin up an unsigned local VM experiment:

```sh
nix develop
cargo install --path crates/anastroctl
nix build .#nixosConfigurations.dev-node-x86_64.config.system.build.developmentIso
anastroctl cluster init ~/my-cluster --cidr <your LAN, e.g. 10.10.0.0/24>
cd ~/my-cluster
```

`cluster init` creates your operator key and age identity, generates `secrets.age`, and validates
the repo. Set `install_disk` in `nodes/node1.toml` to your target disk and, for this development
image only, add `[node.boot] secure_boot = false`. Then:

```sh
# Boot the installer and read its ticket from the console.
anastroctl node inspect <ticket>
anastroctl cluster apply -n node1 --maintenance <ticket>
# Add the node entry printed by apply to ~/.config/anastro/config.toml.
anastroctl cluster bootstrap
anastroctl ui
```

Bootstrap enrolls your device as the first admin when the cluster has no users. Link a model account
in **Settings → Inference**, then start a thread.

Release images are signed with the Anastro project's Secure Boot keys. To run images signed with
your own keys instead, see [Build images](https://docs.anastro.dev/operate/build-images/).
Development images cannot be signed or promoted to production upgrades.

## Who changes the cluster

Every config a node runs must be signed by a key it trusts. Humans hold **operator keys**, which
can change anything. CI can use two narrower keys:

- A **deploy key** applies routine operational tuning on push (release channels and download limits,
  garbage collection, repacking, leases, backup policy, and drain settings). Nodes reject anything
  else it signs.
- A **plan key** only reads running configs to preview diffs on pull requests.

**Only a person with an operator key can change machines or nodes.** That covers machine settings,
guest images and environments, threads, the agent runtime, and adding or editing nodes—anything
that controls what code runs in machines or which hosts receive git tokens and secrets. See
[Who may change what](https://docs.anastro.dev/operate/config-repo/#who-may-change-what).

## Documentation

Read the docs at **[docs.anastro.dev](https://docs.anastro.dev)** (source in
[`sites/docs`](sites/docs)):

- [How it works](https://docs.anastro.dev/start/how-it-works/) and
  [Requirements](https://docs.anastro.dev/start/requirements/)
- [Using Anastro](https://docs.anastro.dev/using/threads/): threads, machines, environments,
  models, GitHub, and secrets
- [Desktop and iPhone apps](https://docs.anastro.dev/using/apps/) and
  [Workspace mounts](https://docs.anastro.dev/using/workspace-mounts/)
- [Running a cluster](https://docs.anastro.dev/operate/overview/): config, installs, backups,
  upgrades, and recovery
- [Reference](https://docs.anastro.dev/reference/cli/): the CLI, `anastro.toml`, API, security
  model, and known limitations

The full design lives in [`docs/spec.md`](docs/spec.md), with "What's built so far" and "Not yet"
notes at the end of each section.

## Repository

| Path | What's inside |
|---|---|
| [`crates/`](crates) | Rust workspace: `anastrod` (all node services in one binary), `anastroctl` (CLI), API, scheduler, workspace filesystem, host agent, and guest agent |
| [`web/`](web) | Web UI, embedded in `anastrod` |
| [`desktop/`](desktop) | Tauri desktop and iOS apps, device enrollment, and native notifications |
| [`agents/`](agents) | Agent runtime sidecar (TypeScript on Node) |
| [`nix/`](nix) | Node OS image, guest images, VM tests, and local clusters |
| [`api/`](api), [`schema/`](schema) | Generated OpenAPI specs, Cedar policies, and config JSON Schema |
| [`examples/`](examples) | Sample config repos for single-node and 3-node clusters |
| [`sites/`](sites) | Landing page and docs site |

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for the dev shell, local stacks, VM clusters, and tests.

## License

Anastro is free software under the [GNU Affero General Public License v3.0 or later](LICENSE).
If you distribute Anastro, or run a modified version as a service others use over a network, you
must offer them its source under the same license. [LICENSE-EXCEPTION.md](LICENSE-EXCEPTION.md)
grants an additional permission for the Claude Agent SDK, which the agents sidecar bundles.
