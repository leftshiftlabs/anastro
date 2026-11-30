# Contributing to Anastro

This is the quick reference. For the full setup guide, see
[Development setup](https://docs.anastro.dev/contributing/development/).

Everyone taking part is expected to follow the [code of conduct](CODE_OF_CONDUCT.md).

## Set up

```sh
nix develop                  # or `direnv allow`
pnpm install                 # web UI, agents sidecar, and sites share one workspace
```

## Run it

Edit the UI against your own cluster with HMR:

```sh
just dev personal       # browser UI with HMR, using the `personal` context
just dev-app personal   # Anastro Dev app, with UI HMR and Rust rebuilds
```

To edit a checkout inside an Anastro machine, run `just dev-machine <machine> personal` on your
signed-in computer. It starts Vite in `/workspace/anastro` and prints a URL to open in that
machine's **Browser** tab, tunneling API calls over your terminal session. See
[Build Anastro inside an Anastro machine](https://docs.anastro.dev/contributing/development/#build-anastro-inside-an-anastro-machine).

To run a local stack from source, start each service in its own terminal:

```sh
just apid       # local Postgres in .data/pg + apid on 127.0.0.1:7443 (API docs at /api/docs)
just machined   # node iroh endpoint on 127.0.0.1:7444
just schedd     # scheduler and reconcilers
just web        # UI on :5173, proxied to apid
just agents     # agents sidecar on 127.0.0.1:7445
```

For full multi-node clusters locally, use `just cluster up ha` (QEMU VMs) or `just kvm-cluster up`
(KVM containers in Colima that can also boot machines). See
[Local clusters](https://docs.anastro.dev/contributing/local-clusters/).

## Make changes

- **Regenerate schemas and clients.** After changing an API or config type, run `just codegen` and
  commit the updated files (`api/openapi/`, `api/policies/`, `schema/`, and the TypeScript
  clients). CI fails on drift.
- **Run checks before pushing.** `just check` runs the same gates as CI: RustSec and cargo-deny,
  a locked compile of the desktop workspace, formatting, clippy, codegen drift, and the Rust, web,
  and sidecar tests. The Nix dev shell includes desktop system libraries; on Ubuntu outside Nix,
  install `pkg-config`, `libgtk-3-dev`, `libwebkit2gtk-4.1-dev`, `libayatana-appindicator3-dev`,
  `librsvg2-dev`, and `libxdo-dev` first.
- **Optional Bazel cache.** With `bazelisk` (included in the dev shell), `just bazel-test` and
  `just bazel-check` share a build cache across worktrees, and `just iso <arch>` builds a dev
  image without Nix rebuilding Rust. Run `just bazel-sync` after editing a `Cargo.toml` or
  lockfile. See [`docs/bazel.md`](docs/bazel.md).
- **Keep the spec honest.** If your change adds or finishes a feature, update the matching "What's
  built so far" or "Not yet" note in [`docs/spec.md`](docs/spec.md).

## Tests

| Suite | Command |
| --- | --- |
| Rust unit and database tests | `just test` |
| Linux-only Rust tests | `just linux-test` |
| Web UI (`web/src/**/*.test.{ts,tsx}`, `web/dev-tunnel.test.mjs`) and sidecar (`agents/src/*.test.ts`) | `pnpm test` in each directory |
| UI end-to-end (`web/e2e/`) | `just web-e2e` |
| Board workflow execution and sidecar recovery | `node web/e2e/workflow-smoke.ts` (after the same builds as `just web-e2e`) |
| Real S3 store | `just s3-test` |
| Machines on KVM (`nix/guest/`, `nix/kvm-e2e/`) | `just kvm-test`, `just kvm-e2e` |
| NixOS VM tests (`nix/tests/`) | `just vm-test single\|ha\|iso` |

CI runs the Rust, web, and sidecar suites. See [Testing](https://docs.anastro.dev/contributing/testing/)
for details on every lane.

The workflow smoke test uses a local model fixture by default. To point it at a live account via
`anastroctl inference proxy`, set `E2E_LIVE_PROXY` to its `/v1/inference` URL,
`E2E_LIVE_CREDENTIAL_FILE` to its credential file, and `E2E_LIVE_MODEL` to an available model (it
sends one short synthetic prompt).

## Commits

Write one short imperative sentence describing what the change does, with no prefix or tag:

```text
Rotate the cluster KEK: anastroctl cluster bundle rekey --kek
Show the right panel toggle in page headers while the panel is closed
Fix the notes lane step's use of an unset exit code
```

Keep each commit focused on one change, including its tests, generated files, and spec notes.

## Sign off your commits

Anastro uses the [Developer Certificate of Origin](https://developercertificate.org/) (DCO). By
adding a `Signed-off-by` line to a commit, you certify that you wrote the change or otherwise have
the right to submit it under the project's license. Add it with `git commit -s`, or sign off
commits you already made with `git rebase --signoff main`. The line must use the same email as the
commit's author. CI checks every commit in a pull request.

## License

By contributing, you agree that your contribution is licensed under the
[AGPL-3.0-or-later](LICENSE), with the additional permission in
[LICENSE-EXCEPTION.md](LICENSE-EXCEPTION.md).
