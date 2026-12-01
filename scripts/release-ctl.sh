#!/usr/bin/env bash
# Builds anastroctl for one target of the pushed tag and packages it with the
# licenses as dist/anastroctl-<version>-<target>.tar.gz
# (.github/workflows/release.yml). Linux targets link statically against musl
# on a runner of that architecture; both macOS targets build on one macOS
# runner. Runs the binary built for the runner's own architecture to check its
# version.
set -euo pipefail
target=${1:?usage: release-ctl.sh <target>}
case $target in
  x86_64-unknown-linux-musl | aarch64-unknown-linux-musl) os=Linux ;;
  aarch64-apple-darwin | x86_64-apple-darwin) os=Darwin ;;
  *) echo "unknown target $target" >&2; exit 2 ;;
esac
arch=${target%%-*}
host_arch=$(uname -m)
if [ "$host_arch" = arm64 ]; then host_arch=aarch64; fi
if [ "$(uname -s)" != "$os" ]; then
  echo "build $target on a $os runner, not $(uname -s)" >&2
  exit 1
fi
if [ "$os" = Linux ] && [ "$host_arch" != "$arch" ]; then
  echo "build $target on an $arch runner, not $host_arch" >&2
  exit 1
fi
read -r version _ < <(scripts/release-version.sh "${GITHUB_REF_NAME:?}")
if [ -n "$(git status --porcelain)" ]; then
  echo "the checkout has changes; releases build only committed sources" >&2
  exit 1
fi

if [ "$os" = Linux ]; then
  sudo apt-get update
  sudo apt-get install -y musl-tools
  export "CC_${target//-/_}=musl-gcc"
fi
rustup target add "$target"
cargo build --release --locked -p anastroctl --target "$target"
bin=${CARGO_TARGET_DIR:-target}/$target/release/anastroctl

if [ "$os" = Linux ]; then
  headers=$(readelf -lW -dW "$bin")
  if grep -qE 'INTERP|\(NEEDED\)' <<<"$headers"; then
    echo "$bin is dynamically linked" >&2
    echo "$headers" >&2
    exit 1
  fi
fi
if [ "$arch" = "$host_arch" ]; then
  printed=$("$bin" --version)
  if [ "$printed" != "anastroctl $version" ]; then
    echo "$bin --version printed \"$printed\", expected \"anastroctl $version\"" >&2
    exit 1
  fi
fi

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
install -m 0755 "$bin" "$stage/anastroctl"
install -m 0644 LICENSE LICENSE-EXCEPTION.md "$stage/"
mkdir -p dist
archive=dist/anastroctl-$version-$target.tar.gz
files=(anastroctl LICENSE LICENSE-EXCEPTION.md)
if [ "$os" = Linux ]; then
  tar --owner=0 --group=0 --numeric-owner -czf "$archive" -C "$stage" "${files[@]}"
else
  COPYFILE_DISABLE=1 tar --uid 0 --gid 0 --no-mac-metadata -czf "$archive" -C "$stage" "${files[@]}"
fi
tar -tvzf "$archive"
