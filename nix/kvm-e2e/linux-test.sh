#!/usr/bin/env bash
# The Linux-only unit tests (cfg(target_os = "linux")) from a Mac: `cargo test`
# in a privileged Linux container (Colima), with the checkout at /src and the
# cargo home and target in a volume (Colima's mounts of the Mac's files are
# slow to build on). Tests that need a namespace, a bridge or nftables run
# as root there.
#
#   linux-test.sh [cargo test args...]   default: -p anastro-hostagent -p anastro-guest
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
volume=${ANASTRO_LINUX_TEST_VOLUME:-anastro-hostagent-kvm}
[ $# -gt 0 ] || set -- -p anastro-hostagent -p anastro-guest

docker run --rm --privileged \
  -v "$root:/src" -v "$volume:/build" -w /src \
  -e CARGO_HOME=/build/cargo -e CARGO_TARGET_DIR=/build/target \
  -e CARGO_INCREMENTAL=0 -e CARGO_PROFILE_DEV_DEBUG=line-tables-only \
  rust:1.95-bookworm bash -c '
    set -euo pipefail
    # The image'"'"'s toolchain, not the newest stable rust-toolchain.toml asks for.
    export RUSTUP_TOOLCHAIN=$(rustup default | cut -d" " -f1)
    apt-get update -qq >/dev/null
    apt-get install -y -qq iproute2 nftables e2fsprogs procps curl >/dev/null
    cargo test "$@"
  ' bash "$@"
