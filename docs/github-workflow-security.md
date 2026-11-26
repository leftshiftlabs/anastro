# GitHub workflow security

`.github/workflows/ci.yml` is the only workflow. It runs on pushes to `main` and
on pull requests targeting `main`, including pull requests from forks.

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
`branches: [main]`. Every other event, filter, shorthand, expression, alias, or
merge key fails the check.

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

- Require a pull request before merging, with review from code owners.
- Require these status checks to pass: `workflow-security`, `rust`,
  `rust-security`, `web`, `agents`, `op-sdk`, `sites`.
- Block force pushes and branch deletion.
- Bypass list: repository admins only, so maintainers can still push to `main`
  directly. Everyone else goes through a reviewed pull request.

Actions settings:

- Workflow permissions: read repository contents only. Do not allow GitHub
  Actions to create or approve pull requests.
- Require actions to be pinned to a full-length commit SHA.
- Fork pull request workflows: require approval for all external contributors.
