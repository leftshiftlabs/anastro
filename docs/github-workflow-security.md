# GitHub workflow security

There are two workflows. `.github/workflows/ci.yml` runs on pushes to `main` and
on pull requests targeting `main`, including pull requests from forks.
`.github/workflows/release.yml` runs only when a `v*` tag is pushed, and builds,
signs, and publishes the release images and the `anastroctl` binaries.

## Why pull requests can run CI

GitHub runs `pull_request` workflows from forks with a read-only
`GITHUB_TOKEN` and without repository secrets. Caches a pull request writes are
scoped to that pull request, so they cannot reach a later `main` run. CI has no
secrets, no write permissions, and no deploy steps, so a malicious pull request
that runs code in CI has nothing to steal and nothing it can push.

The repository does not use `pull_request_target`, `workflow_run`, or any other
event that runs with base-repository privileges. The checker rejects them.

Review still matters for changes that run during CI or later on developer
machines: `.github/`, `build.rs` files, proc macros, vendored crates, `scripts/`,
and lockfiles. `.github/CODEOWNERS` requests maintainer review for those paths.

## The release workflow

`release.yml` is the only workflow that touches secrets or write permissions.
It has seven jobs:

- `image-x86_64` and `image-aarch64` build and sign one image each, on
  `ubuntu-24.04` and `ubuntu-24.04-arm`. They bind to the `release`
  environment, which holds the Secure Boot signing keys.
- `ctl-x86_64-linux`, `ctl-aarch64-linux`, and `ctl-macos` build `anastroctl`
  with `./scripts/release-ctl.sh`: statically linked against musl on
  `ubuntu-24.04` and `ubuntu-24.04-arm`, and for both macOS targets on
  `macos-15`. They have no write permissions. The Linux jobs have no
  environment and no secrets. `ctl-macos` binds to the `release` environment,
  and `./scripts/release-ctl-sign.sh` signs both macOS binaries with the Left
  Shift Logical Developer ID Application certificate and notarizes them with
  Apple.
- `desktop-macos` builds the universal desktop app with
  `./scripts/release-desktop.sh` on `macos-15`. It binds to the `release`
  environment, and `./scripts/release-desktop-sign.sh` signs the app with the
  same certificate and the hardened runtime, notarizes and staples it, and
  packages a signed, notarized, and stapled `.dmg`.
- `publish` waits for all six jobs, downloads their artifacts, attests build
  provenance for them, and publishes the GitHub release.

Several controls stack up:

- Tag-only trigger. The workflow runs only on pushes of `v*` tags, and the tag
  ruleset below lets only admins create, move, or delete those tags. A pull
  request that adds another trigger fails `workflow-security`. Even if its
  edited copy runs, a fork pull request gets a read-only token and no secrets.
- Protected environment. The `release` environment requires a reviewer to
  approve each run and only accepts deployments from `v*` tags. Its secrets
  are not available to any other job, branch, or pull request, even if someone
  edits the workflow.
- Secrets only in the sign steps. `SECUREBOOT_DB_KEY` and `SECUREBOOT_PCR_KEY`
  are passed as environment variables to `./scripts/release-sign.sh`, and the
  Apple signing and notary credentials to `./scripts/release-ctl-sign.sh` and
  `./scripts/release-desktop-sign.sh`, and to no other step. The builds and the
  Nix install run earlier in their jobs and never see them. Both macOS sign
  scripts import the certificate into a temporary keychain
  (`scripts/release-macos-signing.sh`) that they delete when they exit.
- Write permissions only in `publish`. The workflow default stays
  `contents: read`. `publish` alone gets `contents: write` to create the
  release, plus `id-token: write` and `attestations: write` for the
  attestation. It has no environment and no signing keys, and
  `GH_TOKEN: ${{ github.token }}` goes only to `./scripts/release-publish.sh`.
- Artifact attestations. `actions/attest-build-provenance` signs a SLSA
  provenance statement for every file in `dist/` through Sigstore, so users
  can check with `gh attestation verify` that an image or an `anastroctl`
  archive came from this workflow at the tagged commit.

The checker accepts exactly this file, compared against
`RELEASE_WORKFLOW_POLICY`: every job, step, key, input, and value has to match,
and anything extra fails. The relaxations it needs apply only to
`.github/workflows/release.yml`, and some only to specific jobs or steps. The
tag trigger, the `release` environment, the `ubuntu-24.04-arm` and `macos-15`
runners, the `publish` permissions, the secret expressions,
`${{ github.token }}`, the four release actions (`cachix/install-nix-action`,
`actions/upload-artifact`, `actions/download-artifact`,
`actions/attest-build-provenance`), and the release scripts are all
rejected in any other workflow. Within `release.yml`, `macos-15` is accepted
only on `ctl-macos` and `desktop-macos`, and `ubuntu-24.04-arm` only on `image-aarch64` and
`ctl-aarch64-linux`. Outside the approved sign and publish
`env` entries, the checker rejects any expression or `if:` condition
that mentions `secrets` or `token`, in every workflow.

## The workflow checker

The `workflow-security` job runs `scripts/check-github-actions.sh`. It parses
every workflow and local action from the checked-out `HEAD` commit and requires
the index and worktree to match it. It never runs workflow content.

The checker has closed allowlists for action identities, exact commit SHAs,
version annotations, step keys, inputs, input values, expression contexts,
runner labels, reusable workflows, Docker actions, container images, and `run`
commands. The reusable-workflow, Docker-action, job-container, and run-command
image allowlists are empty. The Rust job has one service policy for a
digest-pinned PostgreSQL image, fixed test-only credentials, a loopback-only
port, and an exact health check. Any new workflow feature needs a narrow policy
and rejection tests in `scripts/test-check-github-actions.rb` before a workflow
can use it.

Workflow triggers are closed. A workflow must use exactly `push` with
`branches: [main]`, optionally together with `pull_request` with
`branches: [main]`. The only exception is `release.yml`, which must use exactly
`push` with `tags: ["v*"]`. Every other event, filter, shorthand, expression,
alias, or merge key fails the check.

The root `rust-toolchain.toml` must match the reviewed TOML, and the
`dtolnay/rust-toolchain` input and `RUSTUP_TOOLCHAIN` share the same `1.100.0`
constant.

The `rust-security` job runs the RustSec source checks, their negative tests,
both locked cargo-deny scans, and the optimized regression before
`cargo check`, which is the first command that runs build scripts and proc
macros. Neither Rust job restores or saves a Cargo cache.

## Repository settings

GitHub stores these outside the repository, so set them by hand.

Branch ruleset for `main`:

- Require a pull request before merging. Approving reviews are not required,
  because the project has a single maintainer. `CODEOWNERS` still requests
  review for sensitive paths.
- Require these status checks to pass: `workflow-security`, `rust`,
  `rust-security`, `web`, `agents`, `op-sdk`, `sites`, `dco`.
- Block force pushes and branch deletion.
- Bypass list: repository admins only, so maintainers can still push to `main`
  directly. Everyone else goes through a pull request.

Tag ruleset for `v*`:

- Restrict creations, updates, and deletions.
- Bypass list: repository admins only, so only admins can start a release or
  move or delete a release tag.

Environment `release`:

- Required reviewer: the maintainer.
- Deployment branches and tags: selected tags matching `v*` only.
- Environment secrets: `SECUREBOOT_DB_KEY` and `SECUREBOOT_PCR_KEY` for the
  images, and for the macOS `anastroctl` binaries and desktop app `APPLE_DEVELOPER_ID_P12`
  (base64 of a `.p12` with the Developer ID Application certificate and its
  key), `APPLE_DEVELOPER_ID_PASSWORD`, and an App Store Connect API key for
  notarization: `APPLE_NOTARY_KEY` (the `.p8` contents), `APPLE_NOTARY_KEY_ID`,
  and `APPLE_NOTARY_ISSUER_ID`. Keep them out of repository and organization
  secrets.

Actions settings:

- Workflow permissions: read repository contents only. Do not allow GitHub
  Actions to create or approve pull requests.
- Require actions to be pinned to a full-length commit SHA.
- Fork pull request workflows: require approval for all external contributors.
