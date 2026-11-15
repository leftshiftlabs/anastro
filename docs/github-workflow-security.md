# GitHub pull request workflow security

Pull requests do not run code from their branch. `.github/workflows/ci.yml`
runs only after a push to `main`. The `PR workflow security` check runs from
the protected `main` version of `.github/workflows/pr-workflow-security.yml`
with `contents: read` and no repository secrets.

The check reads the pull request number and exact head commit from GitHub's
event file. It fetches `refs/pull/<number>/head` anonymously from the public
repository into a new temporary bare Git object database, verifies that the
fetched commit equals the event's head SHA, and parses candidate workflow and
local-action blobs with the trusted base-branch checker. It never checks out,
sources, or executes candidate files. The Git subprocesses ignore system and
user configuration, attributes, hooks, replacement objects, alternate object
databases, and the caller's environment. They use `/usr/bin/git` with a fixed
`PATH`.

The workflow, wrappers, checker, and tests listed in
`PullRequestWorkflowSecurityChecker::PROTECTED_PATHS` must match `main` byte
for byte and mode for mode. The checker separately protects every reviewed
Cargo custom-build target and every `build.rs` name that Cargo can implicitly
discover in a package root. This includes names that do not exist on `main`,
so a pull request cannot add a new build script. Package manifests record
whether implicit discovery is active, disabled with `build = false`, or
replaced by an explicit path. Vendored package roots are protected as whole
trees. A pull request that adds, changes, renames, or deletes a protected input
fails. Update those files only through the repository's audited ruleset bypass
process, then rerun the live checker on `main`. Do not grant that bypass to
ordinary contributors or automation that handles pull request content.

The root `rust-toolchain.toml` is protected with its mode and object identity.
The absent legacy `rust-toolchain` fallback and portable case, Unicode, and
path aliases are protected as a namespace. The production checker also
requires the exact reviewed TOML. Its required action input and
`RUSTUP_TOOLCHAIN` value share the same `1.100.0` constant. The environment
override takes precedence over directory and file overrides, including nested
ones, for every Cargo call made by the security job.

The `rust-security` job runs the RustSec source checks, negative tests, both
locked cargo-deny scans, the exact optimized regression, and the Cargo cache
size gate before any candidate-controlled build script or proc macro can run.
The regression wrapper requires the named test and a one-test libtest summary.
`cargo check` is the final command. Neither Rust job restores or saves a Cargo
cache, so candidate code cannot persist poisoned PATH tools, registry data, Git
sources, or build artifacts for a later trusted gate. GitHub processes
`GITHUB_ENV` and `GITHUB_PATH` writes only for later steps; there are no trusted
commands after `cargo check` for those files to influence.

The checker has closed allowlists for action identities, exact commit SHAs,
version annotations, step keys, inputs, input values, expression contexts,
runner labels, reusable workflows, Docker actions, and container images. The
reusable-workflow, Docker-action, job-container, and run-command image
allowlists are empty. The Rust job has one separate service policy for a
digest-pinned PostgreSQL image, fixed test-only credentials, a loopback-only
port, and an exact health check. Its admin password is available only to the
step that creates a `LOGIN CREATEDB` test role and grants it `CREATE` on the
single SQLx bookkeeping database. The test role's URL is available only to
`cargo test --workspace`. Any future workflow feature must add a narrow policy
and rejection tests before the workflow starts using it.

Workflow triggers are also closed. Ordinary workflows must use exactly `push`
with `branches: [main]`. The protected
`.github/workflows/pr-workflow-security.yml` file is the only exception and
must use exactly `pull_request_target` with `branches: [main]` and
`types: [opened, reopened, synchronize]`. The checker rejects every other
event and every shorthand, expression, alias, merge, or extra trigger key.
Local actions cannot declare workflow events, and reusable workflows remain
disabled because `workflow_call` is outside both trigger policies.

## Required GitHub ruleset

Create an active branch ruleset for the repository's default branch with
these exact settings:

- Target branch: `main`.
- Require a pull request before merging.
- Require status checks to pass before merging.
- Required check name: `PR workflow security`, from this repository's GitHub
  Actions integration.
- Require branches to be up to date before merging.
- Block force pushes and branch deletion.
- Keep merge queues disabled until the repository has a separately reviewed
  and secured `merge_group` design. The current workflow has no `merge_group`
  trigger, so a queue would wait for a check that never runs.
- Do not allow bypass for repository administrators, write-role users, or
  ordinary GitHub Apps. Keep only the small audited group used to update the
  protected files above.

In the repository or organization GitHub Actions policy, explicitly allow the
`pull_request_target` event for this repository. GitHub's default public-repo
policy is scheduled to block that event starting December 2, 2026. Do not
enable unsafe pull request checkout. This workflow fetches the candidate only
into a bare object database and never executes it.

GitHub stores rulesets outside this repository. The code cannot create or
verify those settings with the read-only workflow token. Without the required
check rule, a user who can merge may ignore a failed or missing check. The
checker fails closed for stale event SHAs, non-`main` targets, private or
unreachable pull request refs, candidate-controlled `pull_request` workflows,
and any protected-file change, but the GitHub ruleset remains mandatory.
