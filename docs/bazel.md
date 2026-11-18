# Building with Bazel

Bazel builds and tests the Rust workspace, the web UI, the agents sidecar and
opd's 1Password SDK helper, and cross-builds the nodes' binaries, from one
cache that every worktree shares. Cargo, pnpm and Nix stay the source of truth
and keep working on their own: Bazel's view of the workspace is derived from
`Cargo.toml`, `Cargo.lock` and `pnpm-lock.yaml`, and checked.

What Bazel speeds up:

- **Rust.** Each crate is its own action, cached by its inputs, so an edit
  rebuilds that crate and what depends on it, and the test binaries run in
  parallel. A new worktree starts from the shared cache, with no `target/`.
- **The web UI and the agents sidecar.** `pnpm build`, `pnpm typecheck` and
  `pnpm test` run as cached actions over packages fetched from the
  workspace's one lockfile; no `node_modules` is installed in the worktree.
- **The nodes' binaries.** Static musl builds for x86_64 and aarch64 from any
  host (zig's C toolchain, as `cargo zigbuild`), so `just kvm-cluster deploy`
  and a dev ISO (`just iso`) reuse what is already built.

The sites stay outside Bazel: they are deployed on their own, and nothing
built here uses them.

For code generation, build `//crates/xtask`, then run
`bazel-bin/crates/xtask/xtask codegen --check` from the checkout root. The command
reads the committed files there; `bazel run` runs it in a runfiles directory.

## Set up

Install [Bazelisk](https://github.com/bazelbuild/bazelisk), which reads
`.bazelversion` and fetches that Bazel: it is in the dev shell (`nix
develop`), or `brew install bazelisk`. Nothing else: Bazel fetches the Rust
toolchain, Node and zig by checksum.

## Use

| Instead of | Run |
| --- | --- |
| `cargo build -p anastrod` | `bazelisk build //crates/anastrod` (`bazel-bin/crates/anastrod/anastrod`) |
| `cargo test --workspace` | `just bazel-test` (`bazelisk test //...`, with the local Postgres up) |
| `cargo test -p anastro-api --test machines` | `just bazel-test //crates/api:machines` |
| `cargo fmt --check`, `cargo clippy -- -D warnings` | `bazelisk build --config=fmt --config=clippy //...` |
| `pnpm build`, `pnpm typecheck`, `pnpm test` in `web/` | `bazelisk build //web:dist`, `bazelisk test //web:typecheck //web:unit` |
| The same in `agents/` | `bazelisk build //agents:dist`, `bazelisk test //agents:typecheck //agents:unit` |
| The same in `op-sdk/` | `bazelisk build //op-sdk:dist`, `bazelisk test //op-sdk:typecheck //op-sdk:unit` |
| `cargo zigbuild -p anastrod --target aarch64-unknown-linux-musl` | `bazelisk build --config=linux_aarch64 //crates/anastrod` |
| `just check` | `just bazel-check` |

`just kvm-cluster up` and `deploy` build with Bazel when `bazelisk` is on
`PATH`, and with `cargo zigbuild` and pnpm when it is not.

### Targets

Each crate's `BUILD.bazel` calls `cargo_package()` (`bazel/cargo.bzl`), which
declares, with `<lib>` the library's crate name:

- `<lib>`, and its unit tests `<lib>_lib_test`;
- each binary under Cargo's name, and its unit tests `<bin>_bin_test`;
- each integration test under its name (`//crates/api:machines`);
- each example as `<example>_example`;
- `build_script`, when the crate has one.

A BUILD file names only what a crate reads outside `src/`: migrations
(`crates/db`), fixtures, the example config repos. `//crates/anastrod:anastrod_node`
and `//crates/anastroctl:anastroctl_node` (`bazel/node.bzl`) are the binaries
as a node runs them: optimized, with the web UI embedded (`//bazel:embed_ui`).
Everywhere else the UI is not embedded, so an edit to it rebuilds no Rust.

## Keeping Bazel in step with Cargo

A new source file, test or use of a crate already in a `Cargo.toml` needs
nothing. A change to any `Cargo.toml`, `Cargo.lock` or `pnpm-lock.yaml`
needs `just bazel-sync`, committed with it. It writes `bazel/workspace.bzl`
(each crate's targets, features and path dependencies, from `cargo metadata`)
and `MODULE.bazel.lock`. `scripts/bazel-sync.sh --check` writes nothing and
fails when either is stale or a crate has no `BUILD.bazel`.

Bazel's Rust is pinned in `MODULE.bazel` (with checksums, so the toolchain
is shared between output bases); `rust-toolchain.toml` follows stable. The
sync says when the two differ: move `MODULE.bazel`'s versions and
`_RUST_SHA256S` to the new release.

## Images

`just iso <arch>` builds a node's installer ISO with anastrod and anastroctl
from Bazel (`*_node`, static musl), copied to `.data/prebuilt-<arch>`
and read by Nix through `ANASTRO_PREBUILT` with `--impure`
(`nix/prebuilt.nix`): the image skips the Nix build of the Rust workspace. It
still needs a Linux builder of that architecture for the rest of the image.
Without `ANASTRO_PREBUILT` the flake builds `nix/package.nix` as before, with
crane: the third-party crates are a derivation of their own, so an edit to
the workspace rebuilds only its crates. Release images use that path.

## Disk

- **The shared cache**, `~/.cache/bazel-disk`: every action's outputs, for
  every worktree (and other projects that state the same bound in their
  `.bazelrc`). Bazel trims it to 50 GB and to entries used in the last 7
  days while a server sits idle.
- **Bazel's output bases**, `~/.cache/bazel/_bazel_$USER` (or
  `~/Library/Caches/bazel` on some setups): one per worktree, holding its
  outputs and its server, which exits after 15 idle minutes. `bazelisk
  clean --expunge` in a worktree removes its own.

## Differences from Cargo

- **`CARGO_MANIFEST_DIR`** is the crate's path from the workspace root, and
  tests run from the runfiles root, which stands for the repository.
- **Features.** Each crate has the features `cargo test --workspace`
  resolves for it, dev-dependencies included: `anastro-integrations` always
  has `fake` (crates/api's tests turn it on), and third-party crates have the
  workspace's merged features.
- **No stamping.** Bazel's binaries carry no `ANASTRO_GIT_SHA`, so one
  commit's outputs stay cached for the next.
- **Two crates are adjusted** (`MODULE.bazel`): crate_universe gives
  `once_cell` and `ipnet` features on Linux that Cargo does not, so
  `once_cell` is built from its sources with Cargo's features
  (`bazel/third_party`) and `ipnet` gets the serde its feature needs.
- **netwatch.** The `[patch]` to `crates/netwatch` is a path dependency to
  crate_universe; `bazel/crate_universe.patch` makes it record the path
  relative to the workspace, so `MODULE.bazel.lock` names no checkout.
  crate_universe writes a generated `crates/netwatch/BUILD.bazel` while it
  resolves (git-ignored).
- **PATH.** Tests see `/usr/bin:/bin:/usr/sbin:/sbin` (`.bazelrc`), not the
  developer's PATH, and `DATABASE_URL` from the environment.
- **Hoisting.** rules_js links each project's own dependencies and no
  others, where pnpm also puts every package within reach of the rest.
  `@types/react`, which packages use without depending on it, is hoisted to
  the workspace's `node_modules` (`MODULE.bazel`), and the web targets
  depend on it.
- **The sidecar's bundle** names its modules by where esbuild found them,
  Bazel's package store rather than `node_modules/.pnpm`; the code is the
  same.
