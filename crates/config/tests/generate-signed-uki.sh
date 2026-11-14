#!/usr/bin/env bash
set -euo pipefail

repo=$(git rev-parse --show-toplevel)
mode=${1:-write}
case "$mode" in
  write|check) ;;
  *) echo "usage: $0 [write|check]" >&2; exit 2 ;;
esac

# systemd-measure is a Linux binary. Build on the configured pinned
# aarch64-linux builder, which can generate both PE architectures because the
# x86_64 stub is an ordinary derivation input.
output=$(nix build --impure --no-link --print-out-paths --expr "
  let
    f = builtins.getFlake \"path:$repo\";
    keys = builtins.path {
      path = $repo/nix/dev/secureboot;
      name = \"anastro-m7-fixture-keys\";
    };
  in import $repo/crates/config/tests/signed-uki-fixtures.nix {
    pkgs = f.inputs.nixpkgs.legacyPackages.aarch64-linux;
    x86Systemd = f.inputs.nixpkgs.legacyPackages.x86_64-linux.systemd;
    inherit keys;
  }")

files=(
  signed-uki-aarch64.efi
  signed-uki-x86_64-duplicate-osrel.efi
  signed-uki-x86_64-malformed-osrel.efi
  signed-uki-x86_64-release-7.efi
  signed-uki-x86_64.efi
  signed-uki-x86_64-stale-linux.efi
  signed-uki-x86_64-stale-pcrsig.efi
  signed-uki-x86_64-zero-policy.efi
)
for file in "${files[@]}"; do
  target="$repo/crates/config/tests/$file"
  if [ "$mode" = check ]; then
    cmp "$output/$file" "$target"
  else
    install -m 0644 "$output/$file" "$target"
  fi
done

echo "signed UKI fixture regeneration $mode passed"
