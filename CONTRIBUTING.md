# Contributing to Anastro

The full guide is at https://docs.anastro.dev/contributing/development/. This is the short
version.

## Set up

```sh
nix develop                  # or `direnv allow`
pnpm install                 # the web UI, the agents sidecar and the sites: one workspace
```

## Run it

Use your own cluster while editing the UI:

```sh
just dev personal       # browser UI with HMR, using the personal context
just dev-app personal   # Anastro Dev, with UI HMR and Rust rebuilds
```

To edit a checkout inside an Anastro machine, run
`just dev-machine <machine> personal` on your signed-in computer. It starts Vite
in the machine's `/workspace/anastro` checkout and prints a URL to open in that
machine's Browser tab. API requests travel through your computer over the
terminal connection. See the [development guide](https://docs.anastro.dev/contributing/development/#build-anastro-inside-an-anastro-machine)
for setup and another checkout location.

For a local stack, run each service in its own terminal:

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
- Before you push, run `just check`: the RustSec and cargo-deny gates, a locked compile of the
  separate desktop workspace, formatting, clippy, the codegen drift check, and the Rust, web and
  sidecar tests, as CI does. The Nix development shell supplies the desktop libraries. On Ubuntu
  outside Nix, install `pkg-config`, `libgtk-3-dev`, `libwebkit2gtk-4.1-dev`,
  `libayatana-appindicator3-dev`, `librsvg2-dev`, and `libxdo-dev` first.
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
| Web UI and development transport (`web/src/**/*.test.{ts,tsx}`, `web/dev-tunnel.test.mjs`) and sidecar (`agents/src/*.test.ts`) | `pnpm test` in each |
| UI end to end (`web/e2e/`) | `just web-e2e` |
| Board workflow execution and sidecar recovery | After the same builds as `just web-e2e`, `node web/e2e/workflow-smoke.ts` |
| Against a real S3 store | `just s3-test` |
| Machines on KVM (`nix/guest/`, `nix/kvm-e2e/`) | `just kvm-test`, `just kvm-e2e` |
| NixOS VM tests (`nix/tests/`) | `just vm-test single\|ha\|iso` |

CI runs the first and third rows. See [Testing](https://docs.anastro.dev/contributing/testing/)
for what each lane covers.

The workflow smoke test uses a local model fixture by default. To use a live account through
`anastroctl inference proxy`, set `E2E_LIVE_PROXY` to its `/v1/inference` URL,
`E2E_LIVE_CREDENTIAL_FILE` to its credential file, and `E2E_LIVE_MODEL` to an available model.
It sends only a short synthetic stage prompt to that account.

## Commits

Write commit messages as one short sentence in the imperative, saying what the change does, with
no prefix or tag:

```
Rotate the cluster KEK: anastroctl cluster bundle rekey --kek
Show the right panel toggle in page headers while the panel is closed
Fix the notes lane step's use of an unset exit code
```

Keep each commit to one change, with its tests, generated files and spec notes.
