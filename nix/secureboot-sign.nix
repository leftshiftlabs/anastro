{
  coreutils,
  lib,
  mtools,
  openssl,
  python3,
  sbsigntool,
  systemdUkify,
  writeShellApplication,
  xorriso,
  bootEfi,
  imageFile,
  installerUki,
  installerUkiFile,
  isoLabel,
  isoUki,
  publicKeys,
  releaseMetadata,
  releaseStoreLimit,
  systemdBoot,
  uki,
  ukiFile,
  architecture,
  version,
}:

writeShellApplication {
  name = "anastro-secureboot-sign";
  runtimeInputs = [
    coreutils
    mtools
    openssl
    python3
    sbsigntool
    systemdUkify
    xorriso
  ];
  text = ''
    usage() {
      echo "usage: anastro-secureboot-sign <private-keys> <image|installer|iso|release> <unsigned-input> <output>" >&2
      exit 2
    }

    [ "$#" -eq 4 ] || usage
    private_keys=$1
    kind=$2
    source=$3
    output=$4

    case "$kind" in
      image|installer|iso|release) ;;
      *) usage ;;
    esac
    case "$private_keys" in
      /*) ;;
      *) echo "private key directory must be an absolute path" >&2; exit 2 ;;
    esac
    case "$private_keys" in
      /nix/store/*) echo "refusing private keys from the Nix store" >&2; exit 1 ;;
    esac
    [ -d "$private_keys" ] || { echo "private key directory does not exist" >&2; exit 1; }
    { [ -e "$output" ] || [ -L "$output" ]; } && { echo "output already exists: $output" >&2; exit 1; }

    db_key=$private_keys/db.key
    pcr_key=$private_keys/tpm2-pcr-private-key.pem
    for key in "$db_key" "$pcr_key"; do
      [ -f "$key" ] || { echo "missing private signing key: ''${key##*/}" >&2; exit 1; }
      mode=$(stat -c '%a' "$key")
      if (( (8#$mode & 077) != 0 )); then
        echo "private signing key ''${key##*/} must not be readable by group or other users" >&2
        exit 1
      fi
    done

    umask 077
    work=$(mktemp -d)
    trap 'rm -rf "$work"' EXIT

    release_input=
    if [ "$kind" = release ]; then
      release_input=$work/release-input
      python3 ${./secureboot-release-input.py} \
        "$source" "$release_input" \
        ${lib.escapeShellArg ukiFile} "$(stat -c '%s' ${uki}/${ukiFile})" \
        "$(cat ${releaseMetadata}/release-store-file)" \
        ${lib.escapeShellArg releaseStoreLimit} \
        "$(cat ${releaseMetadata}/release-verity-file)"
    fi

    # Read the release tuple from the UKI itself. This parser intentionally
    # has no dependency on pefile: the local signing command must not gain a
    # second, looser metadata path than node admission.
    cat >"$work/read-uki-release.py" <<'PY'
    import json
    import re
    import struct
    import sys

    VERSION = "ANASTRO_RELEASE_VERSION"
    EPOCH = "ANASTRO_RELEASE_EPOCH"
    GENERATION = "ANASTRO_RELEASE_GENERATION"

    path, expected_name = sys.argv[1:]
    data = open(path, "rb").read()
    if len(data) < 0x40 or data[:2] != b"MZ":
        raise SystemExit("release UKI is not PE/COFF")
    pe = struct.unpack_from("<I", data, 0x3C)[0]
    if pe + 24 > len(data) or data[pe:pe + 4] != b"PE\0\0":
        raise SystemExit("release UKI has malformed PE headers")
    sections = struct.unpack_from("<H", data, pe + 6)[0]
    optional_size = struct.unpack_from("<H", data, pe + 20)[0]
    table = pe + 24 + optional_size
    if not 1 <= sections <= 96 or table + sections * 40 > len(data):
        raise SystemExit("release UKI has malformed PE section headers")

    osrel = []
    for index in range(sections):
        header = table + index * 40
        name = data[header:header + 8].rstrip(b"\0")
        if name != b".osrel":
            continue
        virtual_size, raw_size, raw_offset = struct.unpack_from("<I4xII", data, header + 8)
        end = raw_offset + virtual_size
        if not virtual_size or raw_size < virtual_size or end > len(data):
            raise SystemExit("release UKI .osrel is not fully file-backed")
        osrel.append(data[raw_offset:end])
    if len(osrel) != 1:
        raise SystemExit(f"release UKI must contain exactly one .osrel section, found {len(osrel)}")
    if len(osrel[0]) > 64 << 10:
        raise SystemExit("release UKI .osrel exceeds its 65536-byte limit")
    try:
        text = osrel[0].decode("utf-8")
    except UnicodeDecodeError as error:
        raise SystemExit("release UKI .osrel is not UTF-8") from error
    if not text.endswith("\n") or "\r" in text or "\0" in text:
        raise SystemExit("release UKI .osrel does not use canonical LF-terminated lines")

    wanted = {VERSION: [], EPOCH: [], GENERATION: []}
    for line in text.splitlines():
        name, separator, value = line.partition("=")
        if separator and name in wanted:
            wanted[name].append(value)
    for name, values in wanted.items():
        if len(values) != 1:
            raise SystemExit(f"release UKI .osrel must contain one {name} field, found {len(values)}")
        if not values[0]:
            raise SystemExit(f"release UKI .osrel has an empty {name} value")

    encoded_version = wanted[VERSION][0]
    if len(encoded_version) >= 2 and encoded_version[0] == encoded_version[-1] == '"':
        version = encoded_version[1:-1]
    else:
        version = encoded_version
    valid_version = (
        1 <= len(version) <= 128
        and version.isascii()
        and version[0].isalnum()
        and version[-1].isalnum()
        and all(character.isalnum() or character in ".-+" for character in version)
        and all(part for part in version.split("."))
        and version.count("+") <= 1
    )
    if not valid_version:
        raise SystemExit(f"release UKI .osrel has malformed {VERSION}")
    canonical_version = version if re.fullmatch(r"[A-Za-z0-9]+", version) else json.dumps(version)
    if encoded_version != canonical_version:
        raise SystemExit(f"release UKI .osrel {VERSION} is not canonically encoded")

    def number(name, maximum):
        encoded = wanted[name][0]
        if not re.fullmatch(r"[0-9]+", encoded):
            raise SystemExit(f"release UKI .osrel has malformed {name}")
        value = int(encoded)
        if not 1 <= value <= maximum:
            raise SystemExit(f"release UKI .osrel {name} must be between 1 and {maximum}")
        if encoded != str(value):
            raise SystemExit(f"release UKI .osrel {name} is not canonically encoded")
        return value

    identity = {
        "version": version,
        "epoch": number(EPOCH, 256),
        "generation": number(GENERATION, 9223372036854775807),
    }
    if expected_name != f"anastro_{version}.efi":
        raise SystemExit("release UKI .osrel version does not match its filename")
    print(json.dumps(identity, separators=(",", ":"), sort_keys=True))
    PY
    python3 "$work/read-uki-release.py" ${uki}/${ukiFile} ${lib.escapeShellArg ukiFile} \
      >"$work/unsigned-identity.json"

    # Refuse a mismatched public/private split before producing any artifact.
    openssl pkey -in "$db_key" -pubout -outform DER >"$work/db-private.pub"
    openssl x509 -in ${publicKeys}/db.crt -pubkey -noout \
      | openssl pkey -pubin -outform DER >"$work/db-public.pub"
    cmp -s "$work/db-private.pub" "$work/db-public.pub" || {
      echo "db.key does not match the configured public db certificate" >&2
      exit 1
    }
    openssl pkey -in "$pcr_key" -pubout -outform DER >"$work/pcr-private.pub"
    openssl pkey -pubin -in ${publicKeys}/tpm2-pcr-public-key.pem -outform DER >"$work/pcr-public.pub"
    cmp -s "$work/pcr-private.pub" "$work/pcr-public.pub" || {
      echo "PCR private key does not match the configured PCR public key" >&2
      exit 1
    }

    python3 - ${uki}/${ukiFile}.pcrs "$pcr_key" "$work/pcrs.json" "$work/unsigned-identity.json" <<'PY'
    import base64
    import json
    import subprocess
    import sys

    source, private_key, output, identity_path = sys.argv[1:]
    with open(identity_path, encoding="utf-8") as f:
        epoch = json.load(f)["epoch"]
    with open(source, encoding="utf-8") as f:
        policies = json.load(f)
    if set(policies) != {"sha256"}:
        raise SystemExit("PCR policy must contain exactly the sha256 bank")
    entries = policies["sha256"]
    expected = {f"anastro-epoch-{value}" for value in range(1, epoch + 1)}
    found = {entry.get("ref") for entry in entries}
    # systemd emits a policy for each boot phase, all sharing the epoch ref.
    # Every epoch must authorize the same unique set of phase policies.
    phases = {
        reference: [entry.get("pol") for entry in entries if entry.get("ref") == reference]
        for reference in expected
    }
    if (found != expected
        or any(not values or len(values) != len(set(values)) for values in phases.values())
        or len({frozenset(values) for values in phases.values()}) != 1):
        raise SystemExit(
            f"PCR policy references are missing or malformed: expected {sorted(expected)}, got {sorted(str(v) for v in found)}"
        )
    for bank, entries in policies.items():
        for entry in entries:
            # systemd-measure includes the policy reference in this payload.
            try:
                payload = base64.b16decode(entry["tbs"].upper(), casefold=True)
            except (KeyError, TypeError, ValueError) as error:
                raise SystemExit(f"malformed PCR policy for {entry.get('ref')}: {error}") from error
            signature = subprocess.run(
                ["openssl", "dgst", f"-{bank}", "-sign", private_key],
                input=payload,
                check=True,
                capture_output=True,
            ).stdout
            entry["sig"] = base64.b64encode(signature).decode()
    with open(output, "w", encoding="utf-8") as f:
        json.dump(policies, f, separators=(",", ":"), sort_keys=True)
    PY

    ukify build \
      --join-pcrsig=${uki}/${ukiFile} \
      --pcrsig="@$work/pcrs.json" \
      --output="$work/uki-pcr.efi"
    sbsign --key "$db_key" --cert ${publicKeys}/db.crt \
      --output "$work/${ukiFile}" "$work/uki-pcr.efi"
    sbsign --key "$db_key" --cert ${publicKeys}/db.crt \
      --output "$work/installer-${installerUkiFile}" ${installerUki}/${installerUkiFile}
    sbsign --key "$db_key" --cert ${publicKeys}/db.crt \
      --output "$work/iso-${installerUkiFile}" ${isoUki}/${installerUkiFile}
    sbsign --key "$db_key" --cert ${publicKeys}/db.crt \
      --output "$work/systemd-boot.efi" ${systemdBoot}

    for signed in "$work/${ukiFile}" "$work/installer-${installerUkiFile}" "$work/iso-${installerUkiFile}" "$work/systemd-boot.efi"; do
      sbverify --cert ${publicKeys}/db.crt "$signed" >/dev/null
    done
    python3 "$work/read-uki-release.py" "$work/${ukiFile}" ${lib.escapeShellArg ukiFile} \
      >"$work/signed-identity.json"

    patch_esp() {
      local image=$1
      local prefix=$2
      mcopy -o -i "$image@@1M" "$work/systemd-boot.efi" "::$prefix${bootEfi}"
    }

    verify_esp() {
      local image=$1
      local path=$2
      local expected=$3
      local extracted
      extracted=$work/check-$(basename "$path")
      rm -f "$extracted"
      mcopy -i "$image@@1M" "::$path" "$extracted"
      cmp -s "$extracted" "$expected" || {
        echo "unsigned input does not match this signing configuration: $path" >&2
        exit 1
      }
    }

    copy_image() {
      [ -f "$source/${imageFile}" ] || { echo "unsigned image is missing ${imageFile}" >&2; exit 1; }
      mkdir -p "$output"
      cp --reflink=auto "$source/${imageFile}" "$output/${imageFile}"
      chmod u+w "$output/${imageFile}"
      verify_esp "$output/${imageFile}" "${bootEfi}" ${systemdBoot}
      verify_esp "$output/${imageFile}" "/EFI/Linux/${ukiFile}" ${uki}/${ukiFile}
      patch_esp "$output/${imageFile}" ""
      mcopy -o -i "$output/${imageFile}@@1M" "$work/${ukiFile}" "::/EFI/Linux/${ukiFile}"
    }

    copy_installer() {
      [ -f "$source/anastro-installer.raw" ] || { echo "unsigned installer is missing anastro-installer.raw" >&2; exit 1; }
      mkdir -p "$output"
      cp --reflink=auto -L "$source/anastro-installer.raw" "$output/anastro-installer.raw"
      chmod u+w "$output/anastro-installer.raw"
      verify_esp "$output/anastro-installer.raw" "${bootEfi}" ${systemdBoot}
      verify_esp "$output/anastro-installer.raw" "/EFI/Linux/${installerUkiFile}" ${installerUki}/${installerUkiFile}
      verify_esp "$output/anastro-installer.raw" "/anastro${bootEfi}" ${systemdBoot}
      verify_esp "$output/anastro-installer.raw" "/anastro/EFI/Linux/${ukiFile}" ${uki}/${ukiFile}
      patch_esp "$output/anastro-installer.raw" ""
      patch_esp "$output/anastro-installer.raw" "/anastro"
      mcopy -o -i "$output/anastro-installer.raw@@1M" "$work/installer-${installerUkiFile}" "::/EFI/Linux/${installerUkiFile}"
      mcopy -o -i "$output/anastro-installer.raw@@1M" "$work/${ukiFile}" "::/anastro/EFI/Linux/${ukiFile}"
    }

    copy_iso() {
      local name=anastro-installer_${version}.iso
      [ -f "$source/$name" ] || { echo "unsigned ISO is missing $name" >&2; exit 1; }
      mkdir "$work/iso"
      xorriso -osirrox on -indev "$source/$name" -extract / "$work/iso" >/dev/null 2>&1
      cmp -s "$work/iso/anastro${bootEfi}" ${systemdBoot} || {
        echo "unsigned ISO does not match this signing configuration: systemd-boot" >&2
        exit 1
      }
      cmp -s "$work/iso/anastro/EFI/Linux/${ukiFile}" ${uki}/${ukiFile} || {
        echo "unsigned ISO does not match this signing configuration: installed UKI" >&2
        exit 1
      }
      mcopy -i "$work/iso/esp.img" "::${bootEfi}" "$work/iso-systemd-boot.efi"
      mcopy -i "$work/iso/esp.img" "::/EFI/Linux/${installerUkiFile}" "$work/iso-installer.efi"
      cmp -s "$work/iso-systemd-boot.efi" ${systemdBoot} || {
        echo "unsigned ISO does not match this signing configuration: boot image" >&2
        exit 1
      }
      cmp -s "$work/iso-installer.efi" ${isoUki}/${installerUkiFile} || {
        echo "unsigned ISO does not match this signing configuration: installer UKI" >&2
        exit 1
      }
      chmod -R u+w "$work/iso"
      mcopy -o -i "$work/iso/esp.img" "$work/systemd-boot.efi" "::${bootEfi}"
      mcopy -o -i "$work/iso/esp.img" "$work/iso-${installerUkiFile}" "::/EFI/Linux/${installerUkiFile}"
      install -m 0644 "$work/systemd-boot.efi" "$work/iso/anastro${bootEfi}"
      install -m 0644 "$work/${ukiFile}" "$work/iso/anastro/EFI/Linux/${ukiFile}"
      mkdir -p "$output"
      xorriso -as mkisofs -o "$output/$name" \
        -iso-level 3 -rational-rock -volid "$(cat ${isoLabel})" \
        -e /esp.img -no-emul-boot -efi-boot-part --efi-boot-image \
        "$work/iso"
    }

    copy_release() {
      cmp -s "$release_input/${ukiFile}" ${uki}/${ukiFile} || {
        echo "unsigned release does not match this signing configuration" >&2
        exit 1
      }
      install -m 0644 "$work/${ukiFile}" "$release_input/${ukiFile}"
      rm "$release_input/UNSIGNED-SIGNING-INPUT"
      uki_sha256=$(sha256sum "$release_input/${ukiFile}" | cut -d' ' -f1)
      # The verifier pins the whole certificate, not only its public key.
      db_sha256=$(openssl x509 -in ${publicKeys}/db.crt -outform DER | sha256sum | cut -d' ' -f1)
      pcr_sha256=$(sha256sum "$work/pcr-public.pub" | cut -d' ' -f1)
      python3 - "$release_input/ANASTRO-SECURITY.json" "$uki_sha256" "$db_sha256" "$pcr_sha256" \
        "$work/signed-identity.json" ${lib.escapeShellArgs [ ukiFile architecture ]} <<'PY'
    import json
    import sys

    path, uki_sha256, db_sha256, pcr_sha256, identity_path, uki, architecture = sys.argv[1:]
    with open(identity_path, encoding="utf-8") as f:
        identity = json.load(f)
    version = identity["version"]
    epoch = identity["epoch"]
    generation = identity["generation"]
    metadata = {
        "format": 3,
        "version": version,
        "secure_boot": True,
        "pcrs": [7, 11],
        "epoch": epoch,
        "generation": generation,
        "policy_refs": [f"anastro-epoch-{value}" for value in range(1, epoch + 1)],
        "uki": uki,
        "uki_sha256": uki_sha256,
        "architecture": architecture,
        "secure_boot_certificate_sha256": db_sha256,
        "pcr_public_key_sha256": pcr_sha256,
    }
    with open(path, "w", encoding="utf-8") as f:
        json.dump(metadata, f, separators=(",", ":"))
    PY
      rm "$release_input/SHA256SUMS"
      chmod 0644 "$release_input"/*
      (cd "$release_input" && sha256sum -- * >SHA256SUMS)
      mv -T -- "$release_input" "$output"
    }

    case "$kind" in
      image) copy_image ;;
      installer) copy_installer ;;
      iso) copy_iso ;;
      release) copy_release ;;
    esac
    echo "wrote signed $kind to $output"
  '';
  meta.platforms = lib.platforms.linux;
}
