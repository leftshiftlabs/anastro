# Signed UKI fixture provenance

`generate-signed-uki.sh` builds these fixtures through the Nix revision pinned
by `flake.lock` (`nixpkgs` revision
`0bb2eedc20e4739f29e8045034f2828ad7054f8f`). That revision supplies systemd
262, systemd-stub, ukify, systemd-measure, LLVM, OpenSSL, and sbsigntool.

The generator runs on the configured aarch64-linux builder. The aarch64
systemd-measure executable derives policies for both architectures, because
the measurement input is the section byte sequence. It uses the pinned
x86_64 and aarch64 systemd-stub binaries and the repository's public VM fixture
db and PCR key pairs. Payload, os-release, command line, initrd, uname, phase
paths, epoch reference, and signing inputs are fixed in
`signed-uki-fixtures.nix`.

The checked fixtures are:

- `signed-uki-x86_64.efi` and `signed-uki-aarch64.efi`: admitted UKIs whose four
  epoch-1 policies come from pinned systemd-measure.
- `signed-uki-x86_64-stale-linux.efi`: `.linux` changed after policy signing,
  then the whole PE was Authenticode-signed with the trusted test db key.
- `signed-uki-x86_64-stale-pcrsig.efi`: a second valid UKI carrying the first
  UKI's valid `.pcrsig`, then Authenticode-signed with the trusted test db key.
- `signed-uki-x86_64-zero-policy.efi`: valid PCR RSA signatures over all-zero
  policy digests, then trusted Authenticode signing.

`generate-signed-uki.sh check` rebuilds the bounded fixtures and compares every
byte. A mismatch means the pin, generator, tool output, or checked fixture
changed and must be reviewed.
