# PCR 11 admission contract

Anastro release admission implements the PCR 11 measurement contract from the
systemd 262 source pinned by `flake.lock`. It does not call a host
`systemd-measure` binary.

## Supported UKI shape

Both x86_64 and aarch64 releases must be PE32+ EFI applications. The existing
PE and Authenticode checks apply before admission. The UKI must contain exactly
one nonempty, file-backed instance of each of these systemd unified sections:

1. `.linux`
2. `.osrel`
3. `.cmdline`
4. `.initrd`
5. `.uname`
6. `.sbat`
7. `.pcrsig`
8. `.pcrpkey`

The production Nix `ukify` command emits this set. Admission rejects another
systemd unified section, including `.ucode`, `.splash`, `.dtb`, `.profile`,
`.dtbauto`, `.hwids`, or `.efifw`. It also rejects a missing, empty, duplicate,
partially file-backed, overlapping, aliased, misaligned, out-of-bounds, or
nonzero-padded required section. The `.linux` bytes therefore name the actual
kernel payload covered by Authenticode and PCR policy verification.

## Pinned measurement semantics

PCR 11 starts as 32 zero bytes. An event with bytes `event` updates it as:

```text
PCR = SHA256(PCR || SHA256(event))
```

The verifier measures present sections in systemd's canonical order, not PE
header order:

```text
.linux, .osrel, .cmdline, .initrd, .ucode, .splash, .dtb, .uname,
.sbat, .pcrpkey, .profile, .dtbauto, .hwids, .efifw
```

For each section it measures the ASCII section name with one trailing NUL, then
the section's `VirtualSize` bytes. `.pcrsig` is never measured. Empty sections
are invalid in Anastro, although systemd-stub itself skips them.

Starting from that static UKI value, admission derives these four policy
states in this exact order:

```text
enter-initrd
enter-initrd:leave-initrd
enter-initrd:leave-initrd:sysinit
enter-initrd:leave-initrd:sysinit:ready
```

Each colon separates phase words. Each word is measured without a NUL or colon.
For every state, the verifier calculates TPM2 `PolicyPCR` with the SHA-256 bank
and PCR 11. TPM command codes, selection counts, algorithm IDs, and the PCR
selection are marshalled in TPM big-endian form. The policy authorization
payload is the 32-byte `PolicyPCR` digest followed by
`SHA256("anastro-epoch-N")`.

The `.pcrsig` JSON must contain only the `sha256` bank. Every epoch from 1
through the signed release epoch must contain all four policies in the order
above. Admission rejects an extra, missing, duplicate, reordered, stale, zero,
wrong-bank, wrong-phase, or unrelated policy before it can authorize boot. It
then verifies each payload with RSA PKCS#1 v1.5 and SHA-256. The systemd key
fingerprint is SHA-256 over PKCS#1 `RSAPublicKey` DER. Anastro separately
requires `.pcrpkey` to parse to the configured trusted key and binds the same
key's SubjectPublicKeyInfo hash in `ANASTRO-SECURITY.json`.

## Updating systemd

A systemd-stub or systemd-measure update is security-sensitive. Before changing
the pin:

1. Compare `src/fundamental/uki.[ch]`, `src/boot/stub.c`,
   `src/measure/measure-tool.c`, and the TPM policy helpers with this document
   and `crates/config/src/release.rs`.
2. Update the allowed section set, canonical order, event encoding, phase
   paths, and TPM marshalling together.
3. Regenerate both architecture fixtures with
   `crates/config/tests/generate-signed-uki.sh write` on the configured Linux
   builder.
4. Run the same command with `check`, then run the Rust and Nix policy oracle
   tests. The Rust-derived policy bytes must equal pinned `systemd-measure`
   output for both UKI architectures.

If any measurement behavior is unclear, release admission must stay closed
until the Rust implementation and pinned oracle agree.
