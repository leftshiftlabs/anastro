#!/usr/bin/env bash
# Prints "<version> <generation>" for a release tag vMAJOR.MINOR.PATCH, after
# checking it matches the workspace version in Cargo.toml. Releases within
# epoch 1 are ordered by generation = MAJOR * 1000000 + MINOR * 1000 + PATCH,
# so MINOR and PATCH stay below 1000.
set -euo pipefail
tag=${1:?usage: release-version.sh <tag>}
part='(0|[1-9][0-9]{0,2})'
if ! [[ $tag =~ ^v$part\.$part\.$part$ ]]; then
  echo "release tag $tag is not vMAJOR.MINOR.PATCH with each part below 1000" >&2
  exit 1
fi
version=${tag#v}
major=${BASH_REMATCH[1]} minor=${BASH_REMATCH[2]} patch=${BASH_REMATCH[3]}
generation=$((major * 1000000 + minor * 1000 + patch))
if [ "$generation" -lt 1 ]; then
  echo "release tag $tag has no generation" >&2
  exit 1
fi
cargo=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"$/\1/p' Cargo.toml)
if [ "$cargo" != "$version" ]; then
  echo "tag $tag doesn't match the workspace version $cargo in Cargo.toml" >&2
  exit 1
fi
echo "$version $generation"
