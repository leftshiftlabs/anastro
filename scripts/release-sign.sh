#!/usr/bin/env bash
# Signs one architecture's release and installer ISO with the project's
# Secure Boot db and PCR keys from the environment, then names the results for
# the GitHub release in dist/: "<arch>-<file>" for the upgrade files that
# releases.anastro.dev/<tag>/<arch>/ serves, and anastro-<version>-<arch>.iso.
set -euo pipefail
arch=${1:?usage: release-sign.sh <x86_64|aarch64>}
case $arch in
  x86_64 | aarch64) ;;
  *) echo "unknown architecture $arch" >&2; exit 2 ;;
esac
read -r version _ < <(scripts/release-version.sh "${GITHUB_REF_NAME:?}")
out=$PWD/out/$arch

umask 077
keys=$(mktemp -d "${XDG_RUNTIME_DIR:-/dev/shm}/release-keys.XXXXXX")
trap 'rm -rf "$keys"' EXIT
printf '%s\n' "${SECUREBOOT_DB_KEY:?}" >"$keys/db.key"
printf '%s\n' "${SECUREBOOT_PCR_KEY:?}" >"$keys/tpm2-pcr-private-key.pem"
unset SECUREBOOT_DB_KEY SECUREBOOT_PCR_KEY

sign=$out/secureBootSign/bin/anastro-secureboot-sign
"$sign" "$keys" release "$(readlink -f "$out/release")" "$out/signed-release"
"$sign" "$keys" iso "$(readlink -f "$out/iso")" "$out/signed-iso"
rm -rf "$keys"

umask 022
mkdir -p dist
for file in "$out"/signed-release/*; do
  cp "$file" "dist/$arch-${file##*/}"
done
isos=("$out"/signed-iso/*.iso)
if [ "${#isos[@]}" -ne 1 ]; then
  echo "expected one signed ISO, found ${#isos[@]}" >&2
  exit 1
fi
cp "${isos[0]}" "dist/anastro-$version-$arch.iso"
ls -l dist
