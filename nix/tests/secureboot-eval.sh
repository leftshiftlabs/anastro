#!/usr/bin/env bash
set -euo pipefail

repo=$(git rev-parse --show-toplevel)
flake="path:$repo"
public="/. + \"$repo/nix/dev/secureboot/public\""
private="/. + \"$repo/nix/dev/secureboot/private\""
tmp=$(mktemp -d "${TMPDIR:-/tmp}/anastro-secureboot-eval.XXXXXX")
trap 'rm -rf "$tmp"' EXIT

configuration() {
  local secure_boot=$1
  printf '%s' "let
    f = builtins.getFlake \"$flake\";
    node = f.nixosConfigurations.node-x86_64.extendModules {
      modules = [ { anastro.image.secureBoot = $secure_boot; } ];
    };
  in node"
}

safe=$(configuration "{ publicKeys = $public; }")
signer_drv=$(nix eval --impure --raw --expr "$safe.config.system.build.secureBootSign.drvPath")
image_drv=$(nix eval --impure --raw --expr "$safe.config.system.build.image.drvPath")

# The checked-in private keys are public VM fixtures. Their store path is a
# sentinel for the path that the old combined-directory option would add.
private_store=$(nix store add-path "$repo/nix/dev/secureboot/private")
for drv in "$signer_drv" "$image_drv"; do
  if nix-store -qR "$drv" | grep -Fqx "$private_store"; then
    echo "private key directory entered the derivation closure: $drv" >&2
    exit 1
  fi
done

private_line=$(sed -n '2p' "$repo/nix/dev/secureboot/private/db.key")
nix derivation show "$signer_drv" >"$tmp/signer.json"
if grep -Fq "$repo/nix/dev/secureboot/private" "$tmp/signer.json" \
  || grep -Fq "$private_line" "$tmp/signer.json"; then
  echo "private key path or contents entered the signer derivation" >&2
  exit 1
fi

old=$(configuration "{ keys = $private; }")
if nix eval --impure --raw --expr "$old.config.system.build.image.drvPath" \
  >"$tmp/old-key-layout.out" 2>"$tmp/old-key-layout.err"; then
  echo "retired secureBoot.keys option was accepted" >&2
  exit 1
fi
grep -Fq "secureBoot.keys is unsafe and has been removed" \
  "$tmp/old-key-layout.err"

unsafe=$(configuration "{ publicKeys = $private; }")
if nix eval --impure --raw --expr "$unsafe.config.system.build.image.drvPath" \
  >"$tmp/private-public.out" 2>"$tmp/private-public.err"; then
  echo "private keys were accepted as public material" >&2
  exit 1
fi
grep -Fq "contains private keys or the old combined key layout" \
  "$tmp/private-public.err"

echo "secure boot key evaluation checks passed"
