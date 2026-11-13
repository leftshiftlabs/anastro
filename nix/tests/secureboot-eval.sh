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
  local image=$2
  printf '%s' "(let
    f = builtins.getFlake \"$flake\";
    node = f.nixosConfigurations.node-x86_64.extendModules {
      modules = [ { anastro.image = $image // { secureBoot = $secure_boot; }; } ];
    };
  in node)"
}

safe=$(configuration "{ publicKeys = $public; }" "{}")
old=$(configuration "{ keys = $private; }" "{}")
unsafe=$(configuration "{ publicKeys = $private; }" "{}")
production=$(configuration "{}" "{}")
development=$(configuration "{}" "{ development = true; }")

mkdir "$tmp/incomplete-public"
cp "$repo/nix/dev/secureboot/public/db.crt" "$tmp/incomplete-public/"
incomplete="/. + \"$tmp/incomplete-public\""
missing=$(configuration "{ publicKeys = $incomplete; }" "{}")

# Evaluate the matrix in one Nix process. A fresh nixpkgs module evaluation is
# expensive, while these cases share almost all of it.
nix eval --impure --json --expr "{
  signer_drv = $safe.config.system.build.secureBootSign.drvPath;
  image_drv = $safe.config.system.build.image.drvPath;
  old_accepted = (builtins.tryEval $old.config.system.build.image.drvPath).success;
  unsafe_accepted = (builtins.tryEval $unsafe.config.system.build.image.drvPath).success;
  production_accepted = (builtins.tryEval $production.config.system.build.release.drvPath).success;
  development_drv = $development.config.system.build.developmentRelease.drvPath;
  development_signer = (builtins.tryEval $development.config.system.build.secureBootSign.drvPath).success;
  missing_accepted = (builtins.tryEval $missing.config.system.build.release.drvPath).success;
}" >"$tmp/evaluation.json"

signer_drv=$(jq -r .signer_drv "$tmp/evaluation.json")
image_drv=$(jq -r .image_drv "$tmp/evaluation.json")
for refused in old_accepted unsafe_accepted production_accepted missing_accepted; do
  if [ "$(jq -r ".$refused" "$tmp/evaluation.json")" != false ]; then
    echo "$refused unexpectedly evaluated" >&2
    exit 1
  fi
done
[ "$(jq -r .development_signer "$tmp/evaluation.json")" = false ] || {
  echo "development image exposed the production Secure Boot signer" >&2
  exit 1
}
[ "$(jq -r .development_drv "$tmp/evaluation.json")" != null ] || {
  echo "development release output is absent" >&2
  exit 1
}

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

echo "secure boot key evaluation checks passed"
