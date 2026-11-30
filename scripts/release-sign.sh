#!/usr/bin/env bash
# Signs one architecture's release and installer ISO with the project's
# Secure Boot db and PCR keys from the environment, and names the results for
# the GitHub release in dist/: "<arch>-<file>" for the upgrade files and
# anastro-<version>-<arch>.iso. Then writes <arch>-manifest.json, each upgrade
# file's release asset URL, SHA-256 and size, and <arch>-manifest.json.sig, the
# db key's signature over "anastro-release-manifest/1\n" and the manifest.
# releases.anastro.dev/<tag>/<arch>/ serves those two; nodes fetch the files
# from GitHub.
set -euo pipefail
arch=${1:?usage: release-sign.sh <x86_64|aarch64>}
case $arch in
  x86_64 | aarch64) ;;
  *) echo "unknown architecture $arch" >&2; exit 2 ;;
esac
tag=${GITHUB_REF_NAME:?}
read -r version _ < <(scripts/release-version.sh "$tag")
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

umask 022
mkdir -p dist
for file in "$out"/signed-release/*; do
  cp "$file" "dist/$arch-${file##*/}"
done

manifest=dist/$arch-manifest.json
python3 -I - "$out/signed-release" "https://github.com/${GITHUB_REPOSITORY:?}/releases/download/$tag/$arch-" \
  "$tag" "$version" "$arch" >"$manifest" <<'PY'
import hashlib, json, os, sys
release, url, tag, version, arch = sys.argv[1:]
files = []
for name in sorted(os.listdir(release)):
    digest = hashlib.sha256()
    with open(os.path.join(release, name), "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            digest.update(chunk)
    files.append({"name": name, "url": url + name, "sha256": digest.hexdigest(),
                  "size": os.path.getsize(os.path.join(release, name))})
json.dump({"format": 1, "tag": tag, "version": version, "arch": arch, "files": files},
          sys.stdout, indent=2)
sys.stdout.write("\n")
PY
{ printf 'anastro-release-manifest/1\n'; cat "$manifest"; } >"$keys/manifest-message"
openssl dgst -sha256 -sign "$keys/db.key" -out "$keys/manifest.sig" "$keys/manifest-message"
base64 -w0 "$keys/manifest.sig" >"$manifest.sig"
echo >>"$manifest.sig"
rm -rf "$keys"
isos=("$out"/signed-iso/*.iso)
if [ "${#isos[@]}" -ne 1 ]; then
  echo "expected one signed ISO, found ${#isos[@]}" >&2
  exit 1
fi
cp "${isos[0]}" "dist/anastro-$version-$arch.iso"
ls -l dist
