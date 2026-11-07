# Secure Boot keys for the node image (§3.3): `nix run .#secureboot-keys -- <dir>`
# (on Linux). Writes a PK, KEK and db, each a key and certificate, the signed
# EFI variables systemd-boot enrolls them from (PK.auth, KEK.auth, db.auth),
# and the key pair the UKI's PCR 11 values are signed with
# (tpm2-pcr-private-key.pem, tpm2-pcr-public-key.pem). An image built with
# anastro.image.secureBoot.keys = <dir> is signed with db.key and
# tpm2-pcr-private-key.pem; keep PK.key and KEK.key offline, they only sign
# new variables. Given a directory from before the PCR key, it adds just that.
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
    mkdir -p "$dir"
    cd "$dir"
    if [ -e tpm2-pcr-private-key.pem ]; then
      echo "$dir already has keys" >&2
      exit 1
    fi
    if [ ! -e PK.key ]; then
      owner=$(uuidgen)
      for k in PK KEK db; do
        openssl req -new -x509 -newkey rsa:2048 -sha256 -nodes -days 3650 \
          -subj "/CN=$name Secure Boot $k/" -keyout "$k.key" -out "$k.crt" 2>/dev/null
        cert-to-efi-sig-list -g "$owner" "$k.crt" "$k.esl"
      done
      sign-efi-sig-list -g "$owner" -k PK.key -c PK.crt PK PK.esl PK.auth
      sign-efi-sig-list -g "$owner" -k PK.key -c PK.crt KEK KEK.esl KEK.auth
      sign-efi-sig-list -g "$owner" -k KEK.key -c KEK.crt db db.esl db.auth
      rm ./*.esl
    fi
    # RSA: the TPM checks the PCR policy's signature with it.
    openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out tpm2-pcr-private-key.pem 2>/dev/null
    openssl rsa -pubout -in tpm2-pcr-private-key.pem -out tpm2-pcr-public-key.pem 2>/dev/null
    chmod 0600 ./*.key tpm2-pcr-private-key.pem
    echo "wrote Secure Boot keys for $name to $dir"
  '';
}
