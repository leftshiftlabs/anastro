#!/usr/bin/env bash
# The KVM test lane: runs a program in a container with /dev/kvm, Cloud
# Hypervisor, virtiofsd and the guest image (nix/guest/default.nix's
# kvmImage), as on Colima with nested virtualization. The container can't see
# /nix/store, so the image carries the closure.
#
#   nix/guest/kvm.sh test               build anastro-guest-kvm-check and run it
#   nix/guest/kvm.sh run <dir> <cmd>... run <cmd> with <dir> mounted at /work
#
# Linux binaries to run come from `cargo zigbuild --target <arch>-unknown-linux-musl`
# (static, so they run in the image as they are); crates/guest/src/testvm.rs
# boots the guest from the environment the image sets.
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
die() {
  echo "kvm.sh: $*" >&2
  exit 1
}

case "$(docker info --format '{{.Architecture}}' 2>/dev/null)" in
aarch64 | arm64) arch=aarch64 ;;
x86_64 | amd64) arch=x86_64 ;;
"") die "no docker daemon (colima start)" ;;
*) die "unsupported docker architecture" ;;
esac

# Loads the image once per build of it.
image() {
  local out stamp="$root/.data/kvm/image"
  out=$(nix build --no-link --print-out-paths "$root#legacyPackages.$arch-linux.guest.kvmImage")
  mkdir -p "$(dirname "$stamp")"
  if [ "$(cat "$stamp" 2>/dev/null)" != "$out" ] || ! docker image inspect anastro-kvm:dev >/dev/null 2>&1; then
    local loaded
    loaded=$(docker load -q <"$out" | sed -n 's/^Loaded image: //p')
    docker tag "$loaded" anastro-kvm:dev
    echo "$out" >"$stamp"
  fi
}

run() {
  local dir=$1
  shift
  # Colima: vmType vz with nestedVirtualization gives containers /dev/kvm.
  # virtiofsd, as root, sets its capabilities and fails on Docker's default
  # set: give it all of them (still no other devices).
  docker run --rm --device /dev/kvm --cap-add ALL -v "$dir:/work:ro" anastro-kvm:dev "$@"
}

case "${1:-}" in
test)
  target=$arch-unknown-linux-musl
  (cd "$root" && cargo zigbuild -q -p anastro-guest --bin anastro-guest-kvm-check --target "$target")
  image
  run "${CARGO_TARGET_DIR:-$root/target}/$target/debug" /work/anastro-guest-kvm-check
  ;;
run)
  [ $# -ge 3 ] || die "usage: kvm.sh run <dir> <cmd>..."
  shift
  image
  run "$@"
  ;;
*) die "usage: kvm.sh test | run <dir> <cmd>..." ;;
esac
