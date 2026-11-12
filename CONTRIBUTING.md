# Contributing to Anastro

The full guide is at https://docs.anastro.dev/contributing/development/. This is the short
version.

## Set up

```sh
nix develop                  # or `direnv allow`
pnpm install                 # the sites
(cd web && pnpm install)     # the web UI
(cd agents && bun install)   # the agents sidecar
```

## Run it

```sh
just apid       # local Postgres in .data/pg + apid on 127.0.0.1:7443 (HTTP; API docs at /api/docs)
just machined   # the node's iroh endpoint on 127.0.0.1:7444
just schedd     # scheduler and reconcilers
just web        # the UI on :5173, proxied to apid
just agents     # the agents sidecar on 127.0.0.1:7445
```

Whole clusters on your machine: `just cluster up ha` (QEMU VMs) or `just kvm-cluster up`
(containers with `/dev/kvm` in Colima, which also run machines). See
[Local clusters](https://docs.anastro.dev/contributing/local-clusters/).

## Change it

- After changing an API or a config type, run `just codegen` and commit the generated files
  (`api/openapi/`, `api/policies/`, `schema/`, the TypeScript clients). CI fails on drift.
- Before you push, run `just check`: formatting, clippy, the codegen drift check, and the Rust,
  web and sidecar tests, as CI does.
- With Bazel installed (`bazelisk`, in the dev shell), `just bazel-test` and `just bazel-check`
  run the Rust and web checks from a cache every worktree shares, and `just iso <arch>` makes a
  dev image without the Nix build of the Rust. After changing a `Cargo.toml` or a lockfile, run
  `just bazel-sync`. See [`docs/bazel.md`](docs/bazel.md).
- If you changed what's built, update the matching "What's built so far" or "Not yet" note in
  [`docs/spec.md`](docs/spec.md).

## Tests

| Where | Run with |
| --- | --- |
| Rust unit and database tests, in each crate and its `tests/` | `just test` |
| Linux-only Rust tests | `just linux-test` |
| Web UI (`web/src/**/*.test.{ts,tsx}`) and sidecar (`agents/src/*.test.ts`) | `pnpm test`, `bun run test` |
| UI end to end (`web/e2e/`) | `just web-e2e` |
| Against a real S3 store | `just s3-test` |
| Machines on KVM (`nix/guest/`, `nix/kvm-e2e/`) | `just kvm-test`, `just kvm-e2e` |
| NixOS VM tests (`nix/tests/`) | `just vm-test single\|ha\|iso` |

CI runs the first and third rows. See [Testing](https://docs.anastro.dev/contributing/testing/)
for what each lane covers.

## Commits

Write commit messages as one short sentence in the imperative, saying what the change does, with
no prefix or tag:

```
Rotate the cluster KEK: anastroctl secret rekey --kek
Show the right panel toggle in page headers while the panel is closed
Fix the notes lane step's use of an unset exit code
```

Keep each commit to one change, with its tests, generated files and spec notes.
