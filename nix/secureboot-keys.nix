# Secure Boot keys for the node image (§3.3): `nix run .#secureboot-keys -- <dir>`
# (on Linux). Public certificates and enrollment variables go under public/;
# every private key goes under private/. Nix receives only the public directory.
# The local signer reads private/db.key and private/tpm2-pcr-private-key.pem at
# runtime, outside evaluation and builds. Keep private/ off builders and caches.
{
  writeShellApplication,
  openssl,
  efitools,
  util-linux,
}:

writeShellApplication {
  name = "secureboot-keys";
  runtimeInputs = [
    openssl
    efitools
    util-linux
  ];
  text = ''
    dir=''${1:?usage: secureboot-keys <dir> [name]}
    name=''${2:-anastro}
    if [ -e "$dir/PK.key" ] || [ -e "$dir/db.key" ] || [ -e "$dir/tpm2-pcr-private-key.pem" ]; then
      echo "$dir uses the retired combined key layout" >&2
      echo "rotate these keys; do not reuse keys that may have entered a Nix store or cache" >&2
      exit 1
    fi
    if [ -e "$dir/public" ] || [ -e "$dir/private" ]; then
      echo "$dir already has a public or private key directory" >&2
      exit 1
    fi
    umask 077
    mkdir -p "$dir/public" "$dir/private"
    owner=$(uuidgen)
    for k in PK KEK db; do
      openssl req -new -x509 -newkey rsa:2048 -sha256 -nodes -days 3650 \
        -subj "/CN=$name Secure Boot $k/" \
        -keyout "$dir/private/$k.key" -out "$dir/public/$k.crt" 2>/dev/null
      cert-to-efi-sig-list -g "$owner" "$dir/public/$k.crt" "$dir/$k.esl"
    done
    sign-efi-sig-list -g "$owner" -k "$dir/private/PK.key" -c "$dir/public/PK.crt" \
      PK "$dir/PK.esl" "$dir/public/PK.auth"
    sign-efi-sig-list -g "$owner" -k "$dir/private/PK.key" -c "$dir/public/PK.crt" \
      KEK "$dir/KEK.esl" "$dir/public/KEK.auth"
    sign-efi-sig-list -g "$owner" -k "$dir/private/KEK.key" -c "$dir/public/KEK.crt" \
      db "$dir/db.esl" "$dir/public/db.auth"
    rm "$dir"/*.esl
    # Enrollment needs these certificates while creating the authenticated
    # updates, but the image only consumes the updates and db certificate.
    rm "$dir/public/PK.crt" "$dir/public/KEK.crt"
    # RSA: the TPM checks the PCR policy's signature with it.
    openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 \
      -out "$dir/private/tpm2-pcr-private-key.pem" 2>/dev/null
    openssl rsa -pubout -in "$dir/private/tpm2-pcr-private-key.pem" \
      -out "$dir/public/tpm2-pcr-public-key.pem" 2>/dev/null
    chmod 0700 "$dir/private"
    chmod 0600 "$dir/private"/*
    chmod 0755 "$dir/public"
    chmod 0644 "$dir/public"/*
    echo "wrote public material to $dir/public"
    echo "wrote private keys to $dir/private; keep this directory off Nix builders and caches"
  '';
}
