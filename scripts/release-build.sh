#!/usr/bin/env bash
# Builds one architecture's unsigned release, installer ISO and signer for the
# pushed tag into out/<arch>/ (.github/workflows/release.yml). Runs on a runner
# of that architecture.
set -euo pipefail
arch=${1:?usage: release-build.sh <x86_64|aarch64>}
case $arch in
  x86_64 | aarch64) ;;
  *) echo "unknown architecture $arch" >&2; exit 2 ;;
esac
if [ "$(uname -m)" != "$arch" ]; then
  echo "build $arch releases on an $arch runner, not $(uname -m)" >&2
  exit 1
fi
read -r version generation < <(scripts/release-version.sh "${GITHUB_REF_NAME:?}")
if [ -n "$(git status --porcelain)" ]; then
  echo "the checkout has changes; releases build only committed sources" >&2
  exit 1
fi

src="git+file://$PWD?rev=$(git rev-parse HEAD)&shallow=1"
out=out/$arch
mkdir -p "$out"
for output in release iso secureBootSign; do
  nix build --impure --print-build-logs -f nix/release/build.nix \
    --argstr src "$src" --argstr arch "$arch" --argstr version "$version" --arg generation "$generation" \
    "$output" -o "$out/$output"
done
