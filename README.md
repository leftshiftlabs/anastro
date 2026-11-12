# Anastro

Spec: [`docs/spec.md`](docs/spec.md).

## Layout (§16.2)

```
crates/
  anastrod/     multi-call daemon; roles: apid, machined, schedd, keyd, secretd, opd, relay, hostagent, dwfsd
  anastroctl/   operator CLI: validate, config render, signed apply; cluster and node operations over iroh
  api/          axum routers + utoipa; source of api/openapi/{cluster,node}.json and api/policies
  api-types/    shared request/response types
  config/       anastro.toml types, merge, validation, JSON Schema
  db/           sqlx pool + migrations; multi-host primary discovery (§6.2)
  iroh-transport/  HTTP/1.1 over iroh streams, forwarding to apid, enrolled-endpoint checks, relay server
  secretd/      the cluster secret store: KEK in memory, envelope encryption, a local socket (§8.2)
  telemetry/    tracing setup
  xtask/        codegen + drift check
agents/         Pi Durable sidecar (Bun, Hono + zod-openapi) → api/openapi/agents.json
web/            Vite + React 19 UI, TanStack Router/Query, Tailwind v4
api/openapi/    committed OpenAPI documents (CI fails on drift)
schema/         JSON Schema for anastro.toml
examples/       prod (3 CP nodes) and single-node config repos
nix/
  package.nix   anastrod + anastroctl
  modules/      NixOS module: the config-free node image; machined starts what each node's config needs
  clusters/     config repos for local VM clusters: single (1 node), ha (3 nodes)
  cluster.nix   config repo → one QEMU VM per node on a shared network
  tests/        NixOS VM tests (§16.3)
  dev/          local cluster launcher
```

## Develop

```sh
nix develop            # or `direnv allow`
just apid              # local Postgres in .data/pg + apid on 127.0.0.1:7443 (HTTP)
just machined          # iroh on 127.0.0.1:7444: node API, and apid's API forwarded
just web               # UI on :5173, proxied to apid
just agents            # sidecar on 127.0.0.1:7445
```

- API docs (Scalar): http://127.0.0.1:7443/api/docs
- Validate a config repo: `cargo run -p anastroctl -- -C examples/prod validate`
- After changing an API or config type: `just codegen`, then commit the generated files.
- Everything CI runs: `just check`.
- The guest agent in a real microVM: `just kvm-test` boots the guest image (`nix/guest`) under
  Cloud Hypervisor in a Docker container with `/dev/kvm` (on a Mac, Colima with `vmType: vz` and
  `nestedVirtualization: true`; the image is built by the `aarch64-linux` builder).

## Local cluster (VMs)

Each node in a `nix/clusters/<name>` config repo boots as a NixOS VM running the
real module (`nix/modules`), on a private network `192.168.1.0/24`. On macOS this
needs an `aarch64-linux` builder (nix-darwin `nix.linux-builder`) and runs QEMU
with Hypervisor.framework; on Linux it uses KVM.

```sh
just cluster up ha       # 3 nodes: etcd + Patroni + machined + apid on each; or `up single`
just cluster status      # per-node health
just cluster deploy      # cross-build anastrod (seconds) and restart it on every node
just ctl health          # anastroctl over iroh to every node
just ctl whoami          # this Mac's device is the bootstrap admin
just ctl devices list    # approve another device: `anastroctl login` there, `just ctl devices approve <code>` here
just ctl services        # node API (§5.4): also version, restart, logs -f, postgres status|switchover
just ctl apply --dry-run   # edit the repo, then sign and apply it node by node
just ctl backup status    # WAL-G (§7): `backup now` on the primary, `backup verify`, `backup restore -n <node> [--target-time …]`; turn backups on with `apply`
just cluster ssh cp1     # root shell; e.g. `patronictl list`
just cluster crash cp1   # hard-kill a VM; `just cluster start cp1` to bring it back
just cluster down        # keep state; `destroy` to wipe it
```

Node *n* exposes apid HTTP on `127.0.0.1:844n` (`/healthz`, `/api/docs`), iroh on
`127.0.0.1:745n/udp`, and ssh on `222n`. `up` writes `.data/cluster/anastroconfig.toml`
(the §5.5 client file) from each node's endpoint ID; `just ctl` uses it.
The VMs run the `anastrod` from `.data/dev`, which is built on the Mac for
`*-linux-musl` with `cargo zigbuild` and shared into each VM, so Rust changes never rebuild the VM images.
Only changes under `nix/` do. To add a cluster shape, add a config repo under
`nix/clusters/`. Nodes are numbered in name order and node *n* must use
`192.168.1.n`.

Each node's iroh endpoint belongs to `machined`, which serves the node API and
forwards cluster API streams to `apid` over a Unix socket, so node operations
work while Postgres or `apid` is down. Only enrolled endpoints get in (§11.4):
nodes register themselves in Postgres, and `up` makes this Mac's device key (`.data/cluster/device.key`) the
first cluster admin through the bootstrap-admin file (§18.3). In the `ha` cluster each node also runs
its own relay on `192.168.1.n:3340`, pinned as its home relay (§11.3). The Mac reaches
nodes directly; the VM test proves the relay-only path with direct UDP blocked.

The VMs have no `/dev/kvm` on a Mac, so they run no machines. For a cluster
that does, `just kvm-cluster` boots three converged nodes (`controlplane` +
`worker`, Patroni + etcd, `nix/kvm-cluster/repo`) as containers with `/dev/kvm`
in Colima (vmType `vz` with nested virtualization), like `just kvm-e2e`:

```sh
just kvm-cluster up      # build, boot cp1..cp3, unseal; again to start stopped nodes
just kvm-cluster ui      # the web UI, signed in as this Mac's device (the first admin)
just kvm-cluster dev     # Vite on http://localhost:7482/ against the cluster's apid: web/src hot-reloads; sign in by code
just kvm-cluster ctl whoami   # anastroctl against it; `ctl hosts list` shows the three workers
just kvm-cluster deploy  # cross-build anastrod and anastroctl, build web/dist, share the sidecar's sources, restart them
just kvm-cluster shell cp1 patronictl list
just kvm-cluster crash cp1   # kill a node's container; `start cp1` to bring it back
just kvm-cluster down    # keep state; `destroy` to wipe it
```

Colima forwards TCP but not UDP, so the Mac reaches each node through the relay
it runs: node *n*'s relay is on `127.0.0.1:335n` and its apid HTTP on `127.0.0.1:845n`.
Workspaces are on RustFS on cp1. Its state is in `.data/kvm-cluster` and a `/var/lib` volume per node, so
`up` after a change under `nix/` boots each node anew on the new system and keeps its state.

The node image carries no cluster config. A node without one is in maintenance
mode (§3.4): it prints a ticket and takes a first config signed by an operator key
the config lists, either over the network
(`anastroctl apply -n <node> --maintenance <ticket>`, as the single-node VM test does)
or from a read-only `ANASTROCFG` disk (`anastroctl config sign`, as the HA test
does). Booted from the installer (`nix build .#nixosConfigurations.node-aarch64.config.system.build.installer`,
a raw image for a USB stick), the node installs itself to the config's `node.install_disk`
first (the installer's own dm-verity-checked store, block for block) and reboots into it, keeping its key; the single-node VM test installs onto an empty disk. `up` writes it to `.data/dev/seeds/<node>.json`.
machined renders Patroni, etcd, Postgres, apid and relay settings from it under
`/run/anastro` and starts what the node needs. Later configs go through `apply`,
signed by a key the node's current config lists in `cluster.operator_keys` (§4.4).
`up` writes the dev operator key to `.data/cluster/operator.key`, which
`nix/clusters/*` trust. Nodes also admit that key to the node API as an admin
whatever state Postgres is in: `anastroctl --as-operator …`. The node keeps its config in
`/var/lib/anastro-node/config.json`. On an image (not the dev cluster) `/var` is LUKS2,
its key sealed by the node's TPM to the Secure Boot state (PCR 7), so a node needs a TPM.

Nodes start sealed until they have the secrets their config needs (§8): `up`
sends them from `nix/clusters/<name>/secrets.age` with `anastroctl unseal` and the
dev age identity `nix/dev/age.key`. After a config change that references new
secrets, add them (`anastroctl --identity nix/dev/age.key -C nix/clusters/<name> secret set <path>`)
and run `just ctl unseal --identity nix/dev/age.key -C nix/clusters/<name>` before applying.

The dev VMs allow passwordless root SSH from localhost and use a publicly known
operator key and age identity. They are for local use only.

VM tests boot the same clusters with the nix-built package:

```sh
just vm-test single      # boot, migrate, apply a config, back up, restart, restore to a moment and into a new database, verify backups, alerts, OTLP export to a collector, a full reset
just vm-test ha          # bootstrap, enrollment, relay-only paths, revocation, node API, switchover, rolling config apply, backups to S3, failover, rejoin, restore, verification on a replica, replacing a node's disk (unsealed by its peers), resetting a replica into maintenance mode and back, etcd quorum alert, losing every node and restoring the cluster from S3 (`bootstrap --restore-from`)
just vm-repl ha          # same VMs with the NixOS test REPL
```
