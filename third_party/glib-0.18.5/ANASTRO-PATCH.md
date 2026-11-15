# glib 0.18.5 soundness backport

Tauri 2's Linux GTK 0.18 dependency graph cannot select glib 0.20.0, the
first release RustSec marks as fixed for RUSTSEC-2024-0429. This directory is
the published glib 0.18.5 crate with the upstream fix backported.

## Provenance

- Crate: `glib` 0.18.5 from
  <https://crates.io/api/v1/crates/glib/0.18.5/download>
- Published `.crate` SHA-256:
  `233daaf6e83ae6a12a52055f568f9d7cf4671dabb78ff9560ab6da230ce00ee5`
- Upstream release commit and tag:
  `gtk-rs/gtk-rs-core@42b9caf98e03ded086362d9653ca58fe94dc8658`, tag
  `0.18.5`
- Backported commit:
  `gtk-rs/gtk-rs-core@b5a4071e439bef2b5eea76c3aa25e5ae84839e34`, merged by
  <https://github.com/gtk-rs/gtk-rs-core/pull/1343> as
  `05dff0ee696f9bcd8617cd48c4b812d046d440cb`

The crate SHA matches the checksum formerly recorded for glib in
`desktop/Cargo.lock`. The release source's `.cargo_vcs_info.json` names the
same release commit.

## Local difference

The upstream commit changes only `src/variant_iter.rs`: the
`g_variant_get_child` out-pointer is declared mutable and passed as `&mut p`
instead of `&p`. No other published source file is changed. This is the exact
two-line patch from PR 1343.

`scripts/check-rustsec-2024-0429.sh` pins the complete vendored tree digest,
requires the desktop graph to resolve this path copy, and verifies that the
non-test desktop dependency graph still reaches it. The optimized regression
crate at `desktop/security-tests/glib-variant-str-iter` exercises all five
iterator methods named by the advisory.

Remove this backport, its check, and its regression crate once Tauri's stable
Linux backend no longer resolves an affected glib release.
