# Secure Boot keys for the node image (§3.3): `nix run .#secureboot-keys -- <dir>`
# (on Linux). Writes a PK, KEK and db, each a key and certificate, and the
# signed EFI variables systemd-boot enrolls them from (PK.auth, KEK.auth,
# db.auth). An image built with anastro.image.secureBoot.keys = <dir> is signed
# with db.key; keep PK.key and KEK.key offline, they only sign new variables.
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
    if [ -e PK.key ]; then
      echo "$dir already has keys" >&2
      exit 1
    fi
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
    chmod 0600 ./*.key
    echo "wrote Secure Boot keys for $name to $dir"
  '';
}
