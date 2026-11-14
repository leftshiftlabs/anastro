#!/usr/bin/env bash
set -euo pipefail

repo=$(git rev-parse --show-toplevel)
fixture_dir=$(mktemp -d)
trap 'rm -rf "$fixture_dir"' EXIT

build_fixture() {
  local architecture=$1
  local target=$2
  local work="$fixture_dir/$architecture"
  mkdir "$work"
  "${ANASTRO_FIXTURE_CLANG:?run under nix develop}" \
    --target="$target" -fuse-ld=lld -nostdlib \
    -Wl,/subsystem:efi_application -Wl,/entry:efi_main -Wl,/timestamp:0 \
    -o "$work/base.efi" crates/config/tests/fixture-efi.c
  llvm-objcopy \
    --add-section .pcrsig=crates/config/tests/fixture-pcrsig.json \
    --set-section-flags .pcrsig=alloc,load,readonly,data \
    --add-section .pcrpkey=nix/dev/secureboot/public/tpm2-pcr-public-key.pem \
    --set-section-flags .pcrpkey=alloc,load,readonly,data \
    "$work/base.efi" "$work/pcr.efi"
  osslsigncode sign \
    -certs nix/dev/secureboot/public/db.crt \
    -key nix/dev/secureboot/private/db.key \
    -h sha256 -time 0 \
    -in "$work/pcr.efi" \
    -out "$work/signed.efi"
  install -m 0644 "$work/signed.efi" "crates/config/tests/signed-uki-$architecture.efi"
}

cd "$repo"
build_fixture x86_64 x86_64-pc-windows-msvc
build_fixture aarch64 aarch64-pc-windows-msvc
