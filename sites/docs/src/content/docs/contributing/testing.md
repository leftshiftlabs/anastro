---
title: Testing
description: Anastro's test lanes, from unit tests to whole clusters, what each proves, and what CI runs.
sidebar:
  order: 3
---

Tests run in lanes of increasing cost. Run the cheap ones on every change (`just check` covers
them), and the lane that matches what you touched before you push.

| Lane | Command | Needs |
| --- | --- | --- |
| Rust unit and database tests | `just test` | The dev shell |
| Linux-only Rust tests | `just linux-test` | Docker (Colima on a Mac) |
| Web UI and sidecar | `pnpm test` in `web/` and in `agents/` | The dev shell |
| UI end to end | `just web-e2e` | Chrome |
| Real S3 store | `just s3-test` | Docker |
| Guest image in a microVM | `just kvm-test` | Docker with `/dev/kvm` |
| Machines end to end | `just kvm-e2e` | Docker with `/dev/kvm` |
| Before a release | `just preflight`, then `just kvm-e2e --dev --smoke --garage-store` | A Linux builder, Xcode, and Docker with `/dev/kvm` |
| NixOS VM tests | `just vm-test single\|ha\|iso` | An `aarch64-linux` builder on macOS, or KVM on Linux |

## Rust tests

```sh
just test                          # cargo test --workspace, with the local Postgres up
just test -p anastro-api --test threads
```

Database tests are `#[sqlx::test]`s: each gets a scratch database in the local Postgres
(`.data/pg`), which `just test` starts and points `DATABASE_URL` at. Integration tests live in
each crate's `tests/` directory; most API behavior is tested in `crates/api/tests`, against real
Postgres, with `crates/fakehost` standing in for host agents.

Some tests only build on Linux (the host agent's network and VM code, the guest agent). From a
Mac, run them in a privileged Linux container:

```sh
just linux-test                    # default: -p anastro-hostagent -p anastro-guest
just linux-test -p anastro-hostagent   # or any cargo test arguments
```

## Web UI and sidecar

```sh
cd web && pnpm typecheck && pnpm test        # Vitest and Testing Library
cd agents && pnpm typecheck && pnpm test
```

`just web-e2e` is the UI's end-to-end suite: Playwright against `machined` and `apid` serving the
built UI, with the agents sidecar and a scratch database (`web/e2e/stack.ts`). Each browser signs in
through its own `anastroctl ui`, as the first admin's device. It uses your installed Chrome; set
`E2E_CHANNEL` to use another. The specs are in `web/e2e/`.

## A real S3 store

`just s3-test` starts RustFS in Docker, makes a bucket, and runs the object store's checks and
the workspace upload tests against it, STS included:

```sh
just s3-test
```

The tests find the store through `ANASTRO_TEST_S3` (`"<endpoint> <bucket> <key> <secret>"`), so
you can point them at another one.

## Machines on KVM

These lanes need Docker with `/dev/kvm`. On a Mac that's Colima with `vmType: vz` and
`nestedVirtualization: true`; the images are built by the `aarch64-linux` builder.

```sh
just kvm-test                  # boot the guest image under Cloud Hypervisor and check anastro-guest
just kvm-run <dir> <cmd>...    # run a static Linux binary from <dir> in the KVM container
```

`just kvm-e2e` runs the node image's real services for a converged node and a worker-only node,
each a container, and drives them with `anastroctl` through real machines: placement, `bash`,
terminals, isolation, spin-down and resume, live moves between the two, workspaces on S3
(RustFS) with checkpoints, history, restores and forks, and threads against a fake model. It
takes a long time; allow up to two hours.

| Command | Does |
| --- | --- |
| `just kvm-e2e` | Boot the nodes, run the tests, remove the nodes |
| `just kvm-e2e --dev` | Use the `anastrod` from `cargo zigbuild` rather than the Nix package: no package rebuild after a change |
| `just kvm-e2e --local-store` | A directory both nodes mount as the workspaces store, instead of S3 |
| `just kvm-e2e --garage-store` | Garage on node1 as the workspaces store, which node2 reaches through its forwarder |
| `just kvm-e2e --smoke` | Only a machine's boot, a checkpoint into the store and a restore: minutes rather than 90 |
| `just kvm-e2e --keep` | Keep the nodes after the run |
| `just kvm-e2e up` / `test` / `shell [-n <node>]` / `down` / `clean` | Run the steps separately |

The test scripts are in `nix/kvm-e2e/` (`test.sh` and the `test-*.sh` it runs).

## NixOS VM tests

The VM tests boot the config repos in `nix/clusters/` as QEMU VMs running the real node module,
with the Nix-built package. Each run gets its own temporary directory, so several can run at once.

```sh
just vm-test single
just vm-test ha
just vm-test iso
just vm-repl ha                # the same VMs with the NixOS test driver's Python REPL
```

| Test | Covers |
| --- | --- |
| `single` | Installing onto an empty disk, migrations, applying configs (and refusing bad ones), backups, restart, restore to a moment and into a new database, backup verification, alerts, OTLP export to a collector, the secret store, `/var`'s TPM sealing, and a full reset |
| `ha` | Bootstrap, enrollment, relay-only paths, revocation, the node API, switchover, rolling config apply, backups to S3, failover, rejoin, restore, verification on a replica, replacing a node's disk (unsealed by its peers), resetting a replica into maintenance mode and back, the etcd quorum alert, upgrades, and losing every node then restoring the cluster from S3 (`bootstrap --restore-from`) |
| `iso` | Installing from the ISO as a CD-ROM (BMC virtual media), then booting the installed disk with the ISO still in the drive and without it |

In the REPL, `start_all()`, `cp1.shell_interact()`, `cp1.crash()` and `test_script()` drive the
VMs. On Linux the VM tests are also flake checks (`vm-single`, `vm-ha`, `vm-iso`). On macOS,
`just vm-test` keeps the computer awake for the run, since VM clocks drift apart across a sleep.

## CI

`.github/workflows/ci.yml` runs on every push to `main` and every pull request:

| Job | Runs |
| --- | --- |
| `rust` | `cargo fmt --check`, `clippy -D warnings`, `cargo xtask codegen --check`, `cargo test --workspace` |
| `web` | `pnpm codegen` with no diff, `pnpm typecheck`, `pnpm test`, `pnpm build` |
| `agents` | `pnpm codegen` with no diff, `pnpm typecheck`, `pnpm test`, `pnpm build` |

CI doesn't run the S3, KVM or VM test lanes, the UI's end-to-end tests, or the sites' checks: run
the ones your change touches yourself.

## Before a release

Unit tests pass while a release can still fail on a real node: a unit missing a program on its
`PATH`, a systemd sandbox option that changes a syscall's answer, a Nix build that can't vendor a
dependency, an iOS-only compile error. Two steps catch what has broken a rollout before:

1. `just preflight` builds the node system and guest image (the kernel config check and the Nix
   vendoring included), runs the config tests (every config key must have an apply mode), and
   checks the iOS app's library.
2. `just kvm-e2e --dev --smoke --garage-store` boots the node image's real services with
   `/dev/kvm`, starts a machine, checkpoints into the store and restores.

Neither replaces trying the release on one node first: upgrade a replica (`cluster upgrade -n
<node>`) and check it before the rest.
