{
  pkgs,
  keys,
  x86Systemd,
}:

pkgs.runCommand "anastro-signed-uki-fixtures"
  {
    nativeBuildInputs = [
      pkgs.llvm
      pkgs.openssl
      (pkgs.python3.withPackages (python: [ python.pefile ]))
      pkgs.sbsigntool
      pkgs.systemd
      pkgs.systemdUkify
    ];
  }
  ''
    set -euo pipefail
    work=$TMPDIR/fixtures
    mkdir -p "$work" "$out"

    osrelease=$work/os-release
    osrelease7=$work/os-release-7
    osreleaseMalformed=$work/os-release-malformed
    osreleaseDuplicate=$work/os-release-duplicate
    cmdline=$work/cmdline
    initrd=$work/initrd
    printf 'ID=anastro\nIMAGE_ID=anastro\nIMAGE_VERSION=1\nANASTRO_RELEASE_VERSION=1\nANASTRO_RELEASE_EPOCH=1\nANASTRO_RELEASE_GENERATION=1\n' >"$osrelease"
    printf 'ID=anastro\nIMAGE_ID=anastro\nIMAGE_VERSION=7\nANASTRO_RELEASE_VERSION=7\nANASTRO_RELEASE_EPOCH=1\nANASTRO_RELEASE_GENERATION=2\n' >"$osrelease7"
    printf 'ID=anastro\nIMAGE_ID=anastro\nIMAGE_VERSION=1\nANASTRO_RELEASE_VERSION=1\nANASTRO_RELEASE_EPOCH=1\nANASTRO_RELEASE_GENERATION=01\n' >"$osreleaseMalformed"
    printf 'ID=anastro\nIMAGE_ID=anastro\nIMAGE_VERSION=1\nANASTRO_RELEASE_VERSION=1\nANASTRO_RELEASE_EPOCH=1\nANASTRO_RELEASE_EPOCH=2\nANASTRO_RELEASE_GENERATION=1\n' >"$osreleaseDuplicate"
    printf 'init=/nix/store/anastro-fixture/init usrhash=%064d' 0 >"$cmdline"
    printf '070701anastro-minimal-initrd\n' >"$initrd"

    mkdir "$work/tools"
    printf '%s\n' \
      '#!${pkgs.runtimeShell}' \
      'set -euo pipefail' \
      'verb=$1; shift' \
      'if [ "$verb" = policy-digest ]; then' \
      '  exec ${pkgs.systemd}/lib/systemd/systemd-measure policy-digest "$@" --policyref=anastro-epoch-1' \
      'fi' \
      'exec ${pkgs.systemd}/lib/systemd/systemd-measure "$verb" "$@"' \
      >"$work/tools/systemd-measure"
    chmod +x "$work/tools/systemd-measure"

    build_uki() {
      arch=$1
      stub=$2
      payload=$3
      output=$4
      release=$5
      base=$output.base
      policies=$output.policies
      signed=$output.signed
      ukify build \
        --efi-arch="$arch" \
        --stub="$stub" \
        --linux="$payload" \
        --os-release="@$release" \
        --cmdline="@$cmdline" \
        --initrd="$initrd" \
        --uname=6.12.0-anastro-fixture \
        --pcr-public-key=${keys}/public/tpm2-pcr-public-key.pem \
        --pcr-banks=sha256 \
        --policy-digest \
        --json=short \
        --tools="$work/tools" \
        --output="$base" >"$policies"

      python3 - "$policies" "$signed" <<'PY'
import base64
import json
import subprocess
import sys

source, output = sys.argv[1:]
with open(source, encoding="utf-8") as f:
    policies = json.load(f)
assert set(policies) == {"sha256"}
assert len(policies["sha256"]) == 4
for entry in policies["sha256"]:
    assert entry["ref"] == "anastro-epoch-1"
    payload = bytes.fromhex(entry["tbs"])
    signature = subprocess.run(
        ["openssl", "dgst", "-sha256", "-sign", "${keys}/private/tpm2-pcr-private-key.pem"],
        input=payload,
        check=True,
        capture_output=True,
    ).stdout
    entry["sig"] = base64.b64encode(signature).decode()
with open(output, "w", encoding="utf-8") as f:
    json.dump(policies, f, separators=(",", ":"), sort_keys=True)
PY

      ukify build \
        --join-pcrsig="$base" \
        --pcrsig="@$signed" \
        --output="$output"
    }

    sign_uki() {
      input=$1
      output=$2
      sbsign \
        --key ${keys}/private/db.key \
        --cert ${keys}/public/db.crt \
        --output "$output" "$input"
    }

    printf 'Anastro fixture kernel payload A\n' >"$work/linux-a"
    printf 'Anastro fixture kernel payload B\n' >"$work/linux-b"

    build_uki x64 \
      ${x86Systemd}/lib/systemd/boot/efi/linuxx64.efi.stub \
      "$work/linux-a" "$work/x86-a.efi" "$osrelease"
    build_uki x64 \
      ${x86Systemd}/lib/systemd/boot/efi/linuxx64.efi.stub \
      "$work/linux-b" "$work/x86-b.efi" "$osrelease"
    build_uki aa64 \
      ${pkgs.systemd}/lib/systemd/boot/efi/linuxaa64.efi.stub \
      "$work/linux-a" "$work/arm-a.efi" "$osrelease"
    build_uki x64 \
      ${x86Systemd}/lib/systemd/boot/efi/linuxx64.efi.stub \
      "$work/linux-a" "$work/x86-release-7.efi" "$osrelease7"
    build_uki x64 \
      ${x86Systemd}/lib/systemd/boot/efi/linuxx64.efi.stub \
      "$work/linux-a" "$work/x86-malformed-osrel.efi" "$osreleaseMalformed"
    build_uki x64 \
      ${x86Systemd}/lib/systemd/boot/efi/linuxx64.efi.stub \
      "$work/linux-a" "$work/x86-duplicate-osrel.efi" "$osreleaseDuplicate"

    sign_uki "$work/x86-a.efi" "$out/signed-uki-x86_64.efi"
    sign_uki "$work/arm-a.efi" "$out/signed-uki-aarch64.efi"
    sign_uki "$work/x86-release-7.efi" "$out/signed-uki-x86_64-release-7.efi"
    sign_uki "$work/x86-malformed-osrel.efi" "$out/signed-uki-x86_64-malformed-osrel.efi"
    sign_uki "$work/x86-duplicate-osrel.efi" "$out/signed-uki-x86_64-duplicate-osrel.efi"

    # A trusted-signed UKI whose .linux changed after the PCR policy was made.
    python3 - "$work/x86-a.efi" "$work/x86-stale-linux.efi" <<'PY'
import pefile
import sys
from pathlib import Path

source, output = map(Path, sys.argv[1:])
data = bytearray(source.read_bytes())
pe = pefile.PE(data=data, fast_load=True)
section = next(section for section in pe.sections if section.Name.rstrip(b"\0") == b".linux")
data[section.PointerToRawData] ^= 1
output.write_bytes(data)
PY
    sign_uki \
      "$work/x86-stale-linux.efi" \
      "$out/signed-uki-x86_64-stale-linux.efi"

    # A trusted-signed UKI carrying the valid .pcrsig from a different UKI.
    python3 - "$work/x86-a.efi" "$work/x86-b.efi" "$work/x86-stale-pcrsig.efi" <<'PY'
import pefile
import sys
from pathlib import Path

source_a, source_b, output = map(Path, sys.argv[1:])
a = source_a.read_bytes()
b = bytearray(source_b.read_bytes())
pe_a = pefile.PE(data=a, fast_load=True)
pe_b = pefile.PE(data=b, fast_load=True)
section_a = next(section for section in pe_a.sections if section.Name.rstrip(b"\0") == b".pcrsig")
section_b = next(section for section in pe_b.sections if section.Name.rstrip(b"\0") == b".pcrsig")
assert section_a.Misc_VirtualSize == section_b.Misc_VirtualSize
size = section_a.Misc_VirtualSize
a_start = section_a.PointerToRawData
b_start = section_b.PointerToRawData
b[b_start:b_start + size] = a[a_start:a_start + size]
output.write_bytes(b)
PY
    sign_uki \
      "$work/x86-stale-pcrsig.efi" \
      "$out/signed-uki-x86_64-stale-pcrsig.efi"

    # A cryptographically valid PCR signature over a zero policy digest.
    python3 - "$work/x86-a.efi" "$work/x86-zero-policy.efi" <<'PY'
import base64
import hashlib
import json
import pefile
import subprocess
import sys
from pathlib import Path

source, output = map(Path, sys.argv[1:])
data = bytearray(source.read_bytes())
pe = pefile.PE(data=data, fast_load=True)
section = next(section for section in pe.sections if section.Name.rstrip(b"\0") == b".pcrsig")
start = section.PointerToRawData
size = section.Misc_VirtualSize
policies = json.loads(data[start:start + size])
for entry in policies["sha256"]:
    entry["pol"] = "0" * 64
    entry["tbs"] = entry["pol"] + hashlib.sha256(entry["ref"].encode()).hexdigest()
    signature = subprocess.run(
        ["openssl", "dgst", "-sha256", "-sign", "${keys}/private/tpm2-pcr-private-key.pem"],
        input=bytes.fromhex(entry["tbs"]),
        check=True,
        capture_output=True,
    ).stdout
    entry["sig"] = base64.b64encode(signature).decode()
encoded = json.dumps(policies).encode()
assert len(encoded) == size
data[start:start + size] = encoded
output.write_bytes(data)
PY
    sign_uki \
      "$work/x86-zero-policy.efi" \
      "$out/signed-uki-x86_64-zero-policy.efi"
  ''
