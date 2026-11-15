# Anastro patch for RUSTSEC-2026-0215

This directory contains the `yrs` crate from upstream tag `v0.28.1`, commit
`0ab918a9df9976f00bd94575dad7dc9d106502ce`.

Anastro removes the unmaintained `smallstr` dependency covered by
RUSTSEC-2026-0215. The patch replaces only the subset of `SmallString<[u8; 8]>`
that `yrs` uses with an internal `SmallVec<[u8; 8]>`-backed UTF-8 string. It
keeps the same eight-byte inline capacity, mutable append behavior, ordering,
cloning, formatting, dereferencing, and owned-string conversion. Serialization
and CRDT encoding continue to operate on the same `str` bytes.

The upstream crate did not enable `smallstr`'s `serde` feature, and neither
`SplittableString` nor `PrelimString` derives a serialization implementation.
The public `From<&str>` and `Into<Box<str>>` conversions remain unchanged. The
public conversions to and from `smallstr::SmallString<[u8; 8]>` necessarily go
away with the dependency; Anastro does not use them.

The upstream tracking issue is <https://github.com/y-crdt/y-crdt/issues/755>.
Remove this local copy and both `[patch.crates-io]` entries after crates.io has
a reviewed `yrs` release that no longer resolves `smallstr`.
