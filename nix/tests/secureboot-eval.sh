#!/usr/bin/env bash
set -euo pipefail

repo=$(git rev-parse --show-toplevel)
flake="path:$repo"
public_source="$repo/nix/dev/secureboot/public"
private_source="$repo/nix/dev/secureboot/private"
tmp=$(mktemp -d "${TMPDIR:-/tmp}/anastro-secureboot-eval.XXXXXX")
tmp=$(cd "$tmp" && pwd -P)
trap 'rm -rf "$tmp"' EXIT

nix_string() {
  jq -Rn --arg value "$1" '$value'
}

nix_path() {
  printf '/. + %s' "$(nix_string "$1")"
}

copy_public() {
  local name=$1
  mkdir "$tmp/$name"
  cp "$public_source"/* "$tmp/$name/"
}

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

sanitizer() {
  local source=$1
  printf '%s' "(let
    lock = builtins.fromJSON (builtins.readFile $repo/flake.lock);
    nixpkgs = builtins.fetchTree lock.nodes.nixpkgs.locked;
    pkgs = import nixpkgs { system = builtins.currentSystem; };
  in import $repo/nix/secureboot-public.nix {
    inherit (pkgs) lib;
    inherit pkgs;
    source = $source;
  })"
}

signer() {
  printf '%s' "(let
    lock = builtins.fromJSON (builtins.readFile $repo/flake.lock);
    nixpkgs = builtins.fetchTree lock.nodes.nixpkgs.locked;
    pkgs = import nixpkgs { system = \"x86_64-linux\"; };
    fixture = pkgs.writeText \"secureboot-sign-fixture\" \"\";
  in pkgs.callPackage $repo/nix/secureboot-sign.nix {
    bootEfi = \"/EFI/BOOT/BOOTX64.EFI\";
    imageFile = \"anastro.raw\";
    installerUki = fixture;
    installerUkiFile = \"anastro-installer_1.efi\";
    isoLabel = fixture;
    isoUki = fixture;
    publicKeys = fixture;
    releaseMetadata = fixture;
    releaseStoreLimit = \"3G\";
    systemdBoot = fixture;
    uki = fixture;
    ukiFile = \"anastro_1.efi\";
    architecture = \"x86_64\";
    version = \"1\";
  })"
}

assert_build_rejected() {
  local name=$1
  local expression
  expression=$(sanitizer "$(nix_path "$tmp/$name")")
  if nix build --impure --no-link --expr "$expression" >"$tmp/$name.log" 2>&1; then
    echo "$name public material unexpectedly built" >&2
    exit 1
  fi
}

# Every directory starts with the exact supported public set. Each mutation
# below reproduces one way a caller directory previously smuggled other bytes
# into the store.
for name in renamed nested hidden arbitrary hardlink nested-symlink required-symlink case-variant special; do
  copy_public "$name"
done
mkdir "$tmp/incomplete"
cp "$public_source/db.crt" "$tmp/incomplete/"
cp "$private_source/db.key" "$tmp/renamed/operator-signing.pem"
mkdir "$tmp/nested/archive"
cp "$private_source/db.key" "$tmp/nested/archive/db.key"
cp "$private_source/db.key" "$tmp/hidden/.production-key"
secret_marker="anastro-secret-$RANDOM-$RANDOM-$RANDOM"
printf '%s\n' "$secret_marker" >"$tmp/arbitrary/notes.txt"
printf '%s\n' "$secret_marker" >"$tmp/hardlink-source"
ln "$tmp/hardlink-source" "$tmp/hardlink/operator-signing.pem"
ln -s "$private_source" "$tmp/nested-symlink/archive"
mv "$tmp/required-symlink/db.crt" "$tmp/required-symlink-db.crt"
ln -s "$tmp/required-symlink-db.crt" "$tmp/required-symlink/db.crt"
mv "$tmp/case-variant/db.crt" "$tmp/case-variant-db.crt"
mv "$tmp/case-variant-db.crt" "$tmp/case-variant/DB.crt"
mv "$tmp/special/db.crt" "$tmp/special-db.crt"
mkfifo "$tmp/special/db.crt"
ln -s "$public_source" "$tmp/top-level-symlink"

public=$(nix_path "$public_source")
private=$(nix_path "$private_source")
safe=$(configuration "{ publicKeys = $public; }" "{}")
old=$(configuration "{ keys = $private; }" "{}")
unsafe=$(configuration "{ publicKeys = $private; }" "{}")
production=$(configuration "{ publicKeys = null; }" "{}")
project=$(configuration "{}" "{}")
project_explicit=$(configuration "{ publicKeys = $(nix_path "$repo/nix/release/secureboot-public"); }" "{}")
development=$(configuration "{}" "{ development = true; }")

for name in incomplete renamed nested hidden arbitrary hardlink nested-symlink required-symlink case-variant special; do
  value=$(nix_path "$tmp/$name")
  variable_name=${name//-/_}
  printf -v "configuration_$variable_name" '%s' "$(configuration "{ publicKeys = $value; }" "{}")"
done
top_level_symlink=$(configuration "{ publicKeys = $(nix_path "$tmp/top-level-symlink"); }" "{}")
plain_string=$(configuration "{ publicKeys = $(nix_string "$public_source"); }" "{}")
to_path=$(configuration "{ publicKeys = builtins.toPath $(nix_string "$public_source"); }" "{}")

# Evaluate the module matrix in one Nix process. Do not force the development
# release derivation here: its unrelated age-0.12.1 git dependency lacks an
# output hash. The sanitizer build below has no dependency on the Rust package.
nix eval --impure --json --expr "{
  public_key_context = builtins.getContext $safe.config.image.repart.partitions.\"00-esp\".contents.\"/loader/keys/auto/PK.auth\".source;
  admission_cert = $safe.config.systemd.services.anastro-machined.environment.ANASTRO_SECURE_BOOT_CERTIFICATE;
  admission_pcr_key = $safe.config.systemd.services.anastro-machined.environment.ANASTRO_PCR_PUBLIC_KEY;
  old_accepted = (builtins.tryEval $old.config.system.build.image.drvPath).success;
  unsafe_accepted = (builtins.tryEval $unsafe.config.system.build.image.drvPath).success;
  production_accepted = (builtins.tryEval $production.config.system.build.release.drvPath).success;
  project_cert = $project.config.systemd.services.anastro-machined.environment.ANASTRO_SECURE_BOOT_CERTIFICATE;
  project_explicit_cert = $project_explicit.config.systemd.services.anastro-machined.environment.ANASTRO_SECURE_BOOT_CERTIFICATE;
  development_mode = $development.config.anastro.image.development;
  development_signer = (builtins.tryEval $development.config.system.build.secureBootSign.drvPath).success;
  incomplete_accepted = (builtins.tryEval $configuration_incomplete.config.system.build.image.drvPath).success;
  renamed_accepted = (builtins.tryEval $configuration_renamed.config.system.build.image.drvPath).success;
  nested_accepted = (builtins.tryEval $configuration_nested.config.system.build.image.drvPath).success;
  hidden_accepted = (builtins.tryEval $configuration_hidden.config.system.build.image.drvPath).success;
  arbitrary_accepted = (builtins.tryEval $configuration_arbitrary.config.system.build.image.drvPath).success;
  hardlink_accepted = (builtins.tryEval $configuration_hardlink.config.system.build.image.drvPath).success;
  nested_symlink_accepted = (builtins.tryEval $configuration_nested_symlink.config.system.build.image.drvPath).success;
  required_symlink_accepted = (builtins.tryEval $configuration_required_symlink.config.system.build.image.drvPath).success;
  case_variant_accepted = (builtins.tryEval $configuration_case_variant.config.system.build.image.drvPath).success;
  special_accepted = (builtins.tryEval $configuration_special.config.system.build.image.drvPath).success;
  top_level_symlink_accepted = (builtins.tryEval $top_level_symlink.config.system.build.image.drvPath).success;
  plain_string_accepted = (builtins.tryEval $plain_string.config.system.build.image.drvPath).success;
  to_path_accepted = (builtins.tryEval $to_path.config.system.build.image.drvPath).success;
}" >"$tmp/evaluation.json"

module_public_drv=$(jq -r '.public_key_context | keys[0]' "$tmp/evaluation.json")
signer_drv=$(nix eval --impure --raw --expr "$(signer).drvPath")
case "$signer_drv" in
  /nix/store/*-anastro-secureboot-sign.drv) ;;
  *) echo "production Secure Boot signer did not evaluate" >&2; exit 1 ;;
esac
nix derivation show "$signer_drv" >"$tmp/signer.json"
grep -Fq -- '-secureboot-release-input.py' "$tmp/signer.json" || {
  echo "production signer does not include release input validation" >&2
  exit 1
}
case "$(jq -r .admission_cert "$tmp/evaluation.json")" in
  */db.crt) ;;
  *) echo "node admission certificate is not configured" >&2; exit 1 ;;
esac
case "$(jq -r .admission_pcr_key "$tmp/evaluation.json")" in
  */tpm2-pcr-public-key.pem) ;;
  *) echo "node admission PCR key is not configured" >&2; exit 1 ;;
esac
# Without keys of its own, a production image carries the project's.
project_cert=$(jq -r .project_cert "$tmp/evaluation.json")
[ "$project_cert" = "$(jq -r .project_explicit_cert "$tmp/evaluation.json")" ] &&
  [ "$project_cert" != "$(jq -r .admission_cert "$tmp/evaluation.json")" ] || {
  echo "a production image without keys of its own doesn't carry the project's" >&2
  exit 1
}
for refused in \
  old_accepted unsafe_accepted production_accepted incomplete_accepted renamed_accepted nested_accepted \
  hidden_accepted arbitrary_accepted hardlink_accepted nested_symlink_accepted \
  required_symlink_accepted case_variant_accepted special_accepted \
  top_level_symlink_accepted plain_string_accepted to_path_accepted; do
  if [ "$(jq -r ".$refused" "$tmp/evaluation.json")" != false ]; then
    echo "$refused unexpectedly evaluated" >&2
    exit 1
  fi
done
[ "$(jq -r .development_mode "$tmp/evaluation.json")" = true ]
[ "$(jq -r .development_signer "$tmp/evaluation.json")" = false ] || {
  echo "development image exposed the production Secure Boot signer" >&2
  exit 1
}

# The host-system sanitizer build exercises the format validator without
# building Anastro's Rust package or a foreign-system node image.
copy_public safe-copy
safe_expression=$(sanitizer "$(nix_path "$tmp/safe-copy")")
safe_output=$(nix build --impure --no-link --print-out-paths --expr "$safe_expression")
safe_drv=$(nix eval --impure --raw --expr "$safe_expression.drvPath")
expected_files=$'KEK.auth\nPK.auth\ndb.auth\ndb.crt\ntpm2-pcr-public-key.pem'
actual_files=$(find "$safe_output" -maxdepth 1 -type f -exec basename {} \; | sort)
[ "$actual_files" = "$expected_files" ] || {
  echo "sanitized public output has the wrong file set" >&2
  exit 1
}

# A complete caller directory is not an input of either the host sanitizer or
# the module's target-system sanitizer. Only five single-file snapshots are.
caller_store=$(nix store add-path "$tmp/safe-copy")
for drv in "$safe_drv" "$module_public_drv"; do
  if nix-store -qR "$drv" | grep -Fqx "$caller_store"; then
    echo "caller public directory entered the derivation closure: $drv" >&2
    exit 1
  fi
  nix derivation show "$drv" >"$tmp/$(basename "$drv").json"
  if grep -Fq "$tmp/safe-copy" "$tmp/$(basename "$drv").json"; then
    echo "mutable caller path entered a derivation: $drv" >&2
    exit 1
  fi
done

# The checked-in private keys are public VM fixtures. Their directory remains
# a sentinel for the old combined-directory leak.
private_store=$(nix store add-path "$private_source")
for drv in "$module_public_drv" "$signer_drv"; do
  if nix-store -qR "$drv" | grep -Fqx "$private_store"; then
    echo "private key directory entered the derivation closure: $drv" >&2
    exit 1
  fi
done
private_line=$(sed -n '2p' "$private_source/db.key")
nix derivation show "$module_public_drv" >"$tmp/module-public.json"
for derivation in module-public signer; do
  if grep -Fq "$private_source" "$tmp/$derivation.json" || grep -Fq "$private_line" "$tmp/$derivation.json"; then
    echo "private key path or contents entered the $derivation derivation" >&2
    exit 1
  fi
done

# Required-name files with private or malformed content survive the directory
# shape check, so the immutable sanitizer derivation must reject them.
for name in pem-private der-private traditional-private malformed-certificate malformed-auth der-certificate oversized swapped-auth mismatched-db weak-pcr; do
  copy_public "$name"
done
cp "$private_source/db.key" "$tmp/pem-private/tpm2-pcr-public-key.pem"
openssl pkey -in "$private_source/db.key" -outform DER -out "$tmp/der-private/tpm2-pcr-public-key.pem"
if ! openssl rsa -in "$private_source/db.key" -traditional -out "$tmp/traditional-private/tpm2-pcr-public-key.pem" 2>/dev/null; then
  openssl rsa -in "$private_source/db.key" -out "$tmp/traditional-private/tpm2-pcr-public-key.pem" 2>/dev/null
fi
printf '%s\n' 'not a certificate' >"$tmp/malformed-certificate/db.crt"
printf '%s\n' 'not an authenticated EFI variable' >"$tmp/malformed-auth/db.auth"
openssl x509 -in "$public_source/db.crt" -outform DER -out "$tmp/der-certificate/db.crt"
dd if=/dev/zero of="$tmp/oversized/db.crt" bs=16385 count=1 status=none
mv "$tmp/swapped-auth/PK.auth" "$tmp/swapped-PK.auth"
mv "$tmp/swapped-auth/KEK.auth" "$tmp/swapped-auth/PK.auth"
mv "$tmp/swapped-PK.auth" "$tmp/swapped-auth/KEK.auth"
openssl req -new -x509 -key "$private_source/PK.key" -subj '/CN=wrong db certificate/' -days 1 -out "$tmp/mismatched-db/db.crt" 2>/dev/null
openssl genrsa -out "$tmp/weak-pcr.key" 1024 2>/dev/null
openssl rsa -in "$tmp/weak-pcr.key" -pubout -out "$tmp/weak-pcr/tpm2-pcr-public-key.pem" 2>/dev/null
for name in pem-private der-private traditional-private malformed-certificate malformed-auth der-certificate oversized swapped-auth mismatched-db weak-pcr; do
  assert_build_rejected "$name"
done

if grep -R -Fq "$secret_marker" "$tmp"/*.log; then
  echo "secret content appeared in a validation log" >&2
  exit 1
fi

echo "secure boot public material evaluation and closure checks passed"
