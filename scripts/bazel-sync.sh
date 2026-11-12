#!/usr/bin/env bash
# Keeps the Bazel build in step with Cargo, which stays the source of truth
# (docs/bazel.md).
#
#   scripts/bazel-sync.sh           regenerate what Bazel derives from Cargo
#   scripts/bazel-sync.sh --check   fail if any of it is out of date; writes nothing
#
# Derived:
#   bazel/workspace.bzl   each workspace crate's version, targets, features,
#                         path dependencies and build script
#                         (scripts/bazel-derive.py workspace)
#   MODULE.bazel.lock     the pinned crates (Cargo.lock) and packages
#                         (web/pnpm-lock.yaml)
# Checked: a BUILD.bazel in every workspace crate, and bazel/third_party's
# once_cell at Cargo.lock's version. Said: Bazel's pinned Rust differing
# from the stable rustc on PATH (rust-toolchain.toml follows stable).

set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

mode=write
case "${1:-}" in
"") ;;
--check) mode=check ;;
*) echo "usage: $0 [--check]" >&2 && exit 2 ;;
esac

bazel=${BAZEL:-$(command -v bazelisk || command -v bazel || true)}
[ -n "$bazel" ] || { echo "error: no bazelisk on PATH (brew install bazelisk, or nix develop)" >&2; exit 1; }

stale=0
fail() {
  echo "error: $*" >&2
  stale=1
}

generated=$(./scripts/bazel-derive.py workspace)
if [ "$mode" = write ]; then
  printf '%s\n' "$generated" >bazel/workspace.bzl
elif ! printf '%s\n' "$generated" | diff -q - bazel/workspace.bzl >/dev/null; then
  fail "bazel/workspace.bzl is out of date; run just bazel-sync and commit the result"
fi

for crate in $(cargo metadata --format-version 1 --no-deps --locked |
  python3 -c 'import json, os, sys; [print(os.path.relpath(os.path.dirname(p["manifest_path"]))) for p in json.load(sys.stdin)["packages"]]'); do
  [ -f "$crate/BUILD.bazel" ] || fail "$crate has no BUILD.bazel; give it one that calls cargo_package() (docs/bazel.md)"
done

# rust-toolchain.toml follows stable, so Cargo's compiler moves on its own;
# Bazel's is pinned. Said, not failed: the two differ until someone moves it.
bazel_rust=$(sed -n 's/^    versions = \["\(.*\)"\],$/\1/p' MODULE.bazel | sort -u)
path_rust=$(rustc --version 2>/dev/null | awk '{print $2}')
if [ -n "$path_rust" ] && [ "$bazel_rust" != "$path_rust" ]; then
  echo "warning: MODULE.bazel builds with Rust $bazel_rust, the rustc on PATH is $path_rust;" \
    "move its versions, rustfmt_version and _RUST_SHA256S to match" >&2
fi

locked=$(sed -n '/^name = "once_cell"$/{n;s/^version = "\(.*\)"$/\1/p;}' Cargo.lock)
grep -q "crates__once_cell-$locked//" bazel/third_party/BUILD.bazel ||
  fail "bazel/third_party/BUILD.bazel and MODULE.bazel name another once_cell than Cargo.lock's $locked"

# The lockfile records the hashes of Cargo.toml, Cargo.lock and
# web/pnpm-lock.yaml, so resolving the modules is enough to notice a change.
log=$(mktemp)
trap 'rm -f "$log"' EXIT
if [ "$mode" = write ]; then
  "$bazel" mod deps --lockfile_mode=update >/dev/null 2>"$log" || { cat "$log" >&2; exit 1; }
elif ! "$bazel" mod deps --lockfile_mode=error >/dev/null 2>"$log"; then
  if grep -qi 'lockfile' "$log"; then
    fail "MODULE.bazel.lock is out of date; run just bazel-sync and commit the result"
  else
    cat "$log" >&2
    exit 1
  fi
fi

[ "$stale" = 0 ] || exit 1
if [ "$mode" = check ]; then
  echo "bazel: derived files are up to date"
else
  echo "bazel: wrote bazel/workspace.bzl and MODULE.bazel.lock"
fi
