# Anastro

Coding agents on hardware you own.

Anastro turns one server, or three, into a cluster where coding agents work in isolated microVMs.
Agents work in **threads**: conversations you can steer while they run, approve commands in,
roll back and fork. Every command an agent runs is followed by a snapshot of its machine's
files, so rolling a thread back puts its files back too.

The cluster runs itself. Every node boots the same signed, read-only OS image with Postgres, the
scheduler and the agent runtime built in. You keep the cluster's configuration in git, and
`anastroctl` signs it and applies it. There is no SSH and nothing to install on a node.

> **Status:** early and under active development. There are no releases yet: you build the node
> image from source with Nix.

## What you get

- **Threads** with steering, approvals in supervised mode, rollback, forks, side chats and
  sub-agents, in a web UI or from the CLI.
- **Machines**: Cloud Hypervisor microVMs with environments from a Nix flake. Idle machines stop
  to free their compute and resume later on any host; upgrades live-move running machines.
- **Snapshotted workspaces**: every command checkpoints the machine's files, stored as encrypted
  packs on S3, R2 or the node's own disk.
- **A self-managing cluster**: 1, 3 or 5 control-plane nodes, built-in Postgres with automatic
  failover, backups and point-in-time restore, A/B upgrades that roll back on their own.
- **Credentials kept on the control plane**: link a ChatGPT plan or an OpenAI or Anthropic API key
  once per org; machines get hour-long git tokens from a GitHub App and project secrets from
  1Password, and never see the model provider's keys.
- **Security from the first boot**: dm-verity-checked image, Secure Boot, a TPM-sealed data
  partition, signed configs and releases, and key-authenticated connections over
  [iroh](https://iroh.computer), with no public IP or inbound TCP port.

## Get started

You need x86_64 or aarch64 machines with UEFI and a TPM 2.0 (a VM is fine for a first try), and
Nix on your workstation. The [quickstart](https://docs.anastro.dev/start/quickstart/) walks
through it; in short:

```sh
nix build .#nixosConfigurations.dev-node-x86_64.config.system.build.developmentIso   # unsigned local development installer
cargo install --path crates/anastroctl                                # the CLI
cp -r examples/single-node ~/my-cluster                               # a config repo
cd ~/my-cluster
operator_key="$(anastroctl cluster key operator)"                    # creates a unique private key
sed -i.bak "s/GENERATE_WITH_ANASTROCTL_CLUSTER_KEY_OPERATOR/$operator_key/" anastro.toml && rm anastro.toml.bak
anastroctl cluster validate                                           # refuses placeholders and published test keys
anastroctl node inspect <ticket>                                       # what the booted node has
anastroctl cluster apply -n node1 --maintenance <ticket>                      # install it
anastroctl cluster bootstrap                                                  # start the cluster
anastroctl ui                                                         # open the web UI
```

That installer is deliberately limited to local development. Production image
evaluation requires a public Secure Boot directory, and the external signer
must add the db signature and signed PCR 11 epoch policy before packaging. The
operator release signer and node upgrade API both reject unsigned build inputs.

## Documentation

The docs are at **[docs.anastro.dev](https://docs.anastro.dev)** (source in
[`sites/docs`](sites/docs)):

- [How it works](https://docs.anastro.dev/start/how-it-works/) and
  [requirements](https://docs.anastro.dev/start/requirements/)
- [Using Anastro](https://docs.anastro.dev/using/threads/): threads, machines, environments,
  models, GitHub and secrets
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
