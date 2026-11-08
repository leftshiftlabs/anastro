#!/usr/bin/env bash
# The host agent's KVM test (tests/kvm.rs) in a privileged Linux container
# with /dev/kvm: it builds anastrod and the stand-in guest agent, makes a
# guest image, and runs the test. From a Mac, with Colima (vz, nested
# virtualization):
#
#   docker run --rm --privileged --init \
#     -v "$PWD":/src -v "$WORK":/work -v anastro-kvm:/build \
#     rust:1.95-bookworm /src/crates/hostagent/tests/kvm.sh
#
# $WORK holds `kernel` (a Cloud Hypervisor guest kernel, e.g. Image-arm64
# from github.com/cloud-hypervisor/linux releases), `alpine.tar` (an Alpine
# root filesystem with socat), and nix/store with cloud-hypervisor and
# virtiofsd for the container's architecture and their closures. Builds go
# in /build, a volume: Colima's mounts of the Mac's files can't run
# binaries.
#
# As on a node, with each VM a transient unit in workloads.slice and Cloud
# Hypervisor as its own user: run it with `docker exec -e
# ANASTRO_TEST_SUPERVISOR=systemd -e ANASTRO_TEST_VM_USER=anastro-vm` in a
# container of the same image that boots systemd (`--cgroupns=host --tmpfs
# /run`, with the systemd package and an anastro-vm user in group kvm).
set -euo pipefail

export CARGO_HOME=/build/cargo CARGO_TARGET_DIR=/build/target
# The image's toolchain, not the newest stable that rust-toolchain.toml asks for.
RUSTUP_TOOLCHAIN="$(rustup default | cut -d' ' -f1)"
export RUSTUP_TOOLCHAIN
arch=$(uname -m)

apt-get update -qq
apt-get install -y -qq iproute2 nftables e2fsprogs procps >/dev/null

cd /src
cargo build -q -p anastrod
# Static, for the guest's musl userland.
RUSTFLAGS="-C target-feature=+crt-static" \
	cargo build -q -p anastro-hostagent --example guest_stub --target "$arch-unknown-linux-gnu"

mkdir -p /nix
cp -a /work/nix/store /nix/

img=/build/image
rm -rf "$img"
mkdir -p "$img/root"
tar -C "$img/root" -xf /work/alpine.tar
mkdir -p "$img/root/proc" "$img/root/sys" "$img/root/dev" "$img/root/rw" "$img/root/workspace"
install -m 0755 crates/hostagent/tests/kvm/init "$img/root/init"
install -m 0755 "$CARGO_TARGET_DIR/$arch-unknown-linux-gnu/debug/examples/guest_stub" "$img/root/usr/local/bin/guest_stub"
ln -sf /tmp/resolv.conf "$img/root/etc/resolv.conf"
mkfs.ext4 -q -F -d "$img/root" "$img/rootfs" 256M
rm -rf "$img/root"
cp /work/kernel "$img/kernel"
echo "root=/dev/vda ro rootfstype=ext4 init=/init" >"$img/cmdline"

for p in cloud-hypervisor virtiofsd; do
	PATH="$(echo /nix/store/*-"$p"-*/bin):$PATH"
done
export PATH
cloud-hypervisor --version
ANASTRO_TEST_GUEST_IMAGE="$img" ANASTRO_TEST_ANASTROD="$CARGO_TARGET_DIR/debug/anastrod" \
	cargo test -p anastro-hostagent --test kvm -- --ignored --nocapture
