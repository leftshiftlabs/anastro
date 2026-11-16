# Anastro

Coding agents on hardware you own.

Anastro turns your servers into a cluster where coding agents work in isolated machines.
Agents work in **threads**: conversations you can steer while they run, approve commands in,
roll back and fork. Every command an agent runs is followed by a snapshot of its machine's
files, so rolling a thread back puts its files back too.

The cluster runs itself. Every node boots the same signed, read-only OS image with Postgres, the
scheduler and the agent runtime built in. You keep the cluster's configuration in git, and
`anastroctl` signs it and applies it. There is no SSH and nothing to install on a node.

> **Status:** early and under active development. There are no releases yet: you build the node
> image from source with Nix.

## What you get

- **Threads** with steering, supervised approvals, rollback, forks, side chats and sub-agents.
  Start with a project or a one-off conversation. Switch model accounts with a context handoff,
  and choose whether a usage-limited thread resumes when its limit resets.
- **Machines**: Linux microVMs under Cloud Hypervisor, plus macOS VMs on dedicated Apple Silicon
  Tart workers. Projects can set default environments and required worker capabilities. Dedicated
  Linux workers can assign exclusive GPUs or USB controllers through VFIO.
- **A shared workspace for you and the agent**: terminals, file editing, diffs and a browser in
  the UI, interactive HTML previews in chat, and native apps for macOS, Linux, Windows and iPhone.
- **Snapshotted workspaces**: every command checkpoints the machine's files, stored as encrypted
  packs on S3, R2, Garage on the cluster's own storage nodes, or the node's own disk. Pin snapshots, mount them on your workstation, or take
  over a stopped machine's workspace for local editing.
- **GitHub workflows**: repository-scoped credentials for `git` and `gh`, signed API commits,
  pull request reviews and comments, and ordered PR stacks.
- **MCP in both directions**: connectors give threads tools, resources and prompts from remote MCP
  servers with per-user authentication, and MCP clients on your computer use Anastro through
  `anastroctl mcp serve`.
- **A self-managing cluster**: 1, 3 or 5 control-plane nodes, built-in Postgres with automatic
  failover, backups and point-in-time restore, A/B upgrades that roll back on their own.
- **Credentials kept on the control plane**: link a ChatGPT or Claude plan, or an OpenAI or Anthropic API key,
  once per org; machines get hour-long git tokens from a GitHub App and project secrets from
  1Password, and never see the model provider's keys.
- **Security from the first boot**: dm-verity-checked image, Secure Boot, a TPM-sealed data
  partition, signed configs and releases, and key-authenticated connections over
  [iroh](https://iroh.computer), with no public IP or inbound TCP port.

Idle machines stop to free compute. Compatible Linux machines can move live; Mac and device-backed
machines have different move and restart limits. The Mac, physical device and live storage paths
still need hardware or service verification. See [known limitations](https://docs.anastro.dev/reference/limitations/).

## Get started

You need x86_64 or aarch64 machines with UEFI and a TPM 2.0 (a VM is fine for a first try), and
Nix on your workstation. The [quickstart](https://docs.anastro.dev/start/quickstart/) walks
through a single-node install, including image signing, secrets and the first admin. For an
unsigned local VM experiment, start with:

```sh
nix develop
cargo install --path crates/anastroctl
nix build .#nixosConfigurations.dev-node-x86_64.config.system.build.developmentIso
anastroctl cluster init ~/my-cluster --cidr <your LAN, e.g. 10.10.0.0/24>
cd ~/my-cluster
```

`cluster init` fills in your operator key and age recipient, generates `secrets.age`, and
validates the repo. Set `install_disk` in `nodes/node1.toml` to the target disk. For this
development image only, add `[node.boot] secure_boot = false` to that node file. Then:

```sh
# Boot the installer and read its ticket from the console.
anastroctl node inspect <ticket>
anastroctl cluster apply -n node1 --maintenance <ticket>
# Add the node entry printed by apply to ~/.config/anastro/config.toml.
anastroctl cluster bootstrap
anastroctl ui
```

Bootstrap enrolls the invoking device as the first admin when the cluster has no users.
Link a model account in Settings, then start a one-off thread or create a project.

Production requires your own Secure Boot keys and an external signing step. Follow
[Build images](https://docs.anastro.dev/operate/build-images/) for that path. Development
images cannot be signed or admitted as production upgrade releases.

## Who changes the cluster

Every config a node runs is signed by an operator key, and people hold those keys. CI applies
configs on push with a **deploy key**, which can change only upgrades and operational tuning:
release channel and window, download limits, garbage collection, repacking, leases, backup policy
and drain settings. Nodes refuse anything else it signs. Pull requests get a plan from a **plan
key**, which only reads.

**Machines are managed by a person with an operator key**, never by CI. That covers machine
settings, guest images and environments, threads and the agent runtime, and adding or changing
nodes. These decide what code runs inside machines and which hosts receive their workloads, git
tokens and secrets: a bad guest image or a rogue worker gets every secret its machines are given.
See [who may change what](https://docs.anastro.dev/operate/config-repo/#who-may-change-what).

## Documentation

The docs are at **[docs.anastro.dev](https://docs.anastro.dev)** (source in
[`sites/docs`](sites/docs)):

- [How it works](https://docs.anastro.dev/start/how-it-works/) and
  [requirements](https://docs.anastro.dev/start/requirements/)
- [Using Anastro](https://docs.anastro.dev/using/threads/): threads, machines, environments,
  models, GitHub and secrets
- [Desktop and iPhone apps](https://docs.anastro.dev/using/apps/) and
  [workspace mounts](https://docs.anastro.dev/using/workspace-mounts/)
- [Running a cluster](https://docs.anastro.dev/operate/overview/): config, installs, backups,
  upgrades and recovery
- [Reference](https://docs.anastro.dev/reference/cli/): the CLI, `anastro.toml`, the API, the
  security model and known limitations

The full design is in [`docs/spec.md`](docs/spec.md). Each section says what's built so far and
what isn't yet.

## Repository

| Path | What's there |
|---|---|
| [`crates/`](crates) | The Rust workspace: `anastrod` (every node service, one binary), `anastroctl` (the CLI), the API, scheduler, workspace filesystem, host agent and guest agent |
| [`web/`](web) | The web UI, embedded in `anastrod` |
| [`desktop/`](desktop) | Tauri desktop and iOS apps, device enrollment and native notifications |
| [`agents/`](agents) | The agent runtime sidecar (TypeScript, Node) |
| [`nix/`](nix) | The node OS image, guest images, VM tests and local clusters |
| [`api/`](api), [`schema/`](schema) | Generated OpenAPI documents, Cedar policies and the config's JSON Schema |
| [`examples/`](examples) | Config repos for a single node and a three-node cluster |
| [`sites/`](sites) | This project's website and docs |

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for the dev shell, running the stack locally, local VM
clusters and tests.

## License

Apache License 2.0.
