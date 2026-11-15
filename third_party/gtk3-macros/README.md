# GTK 0.18 macro patches

Tauri 2's Linux runtime still requires the GTK 0.18 dependency line. The
published `glib-macros` 0.18.5 and `gtk3-macros` 0.18.2 releases depend on
`proc-macro-error` 1.0.4, which is unmaintained under RUSTSEC-2024-0370.

These directories contain the source and license files from those exact
crates.io releases. Each normalized `Cargo.toml` replaces the
`proc-macro-error` dependency with the maintained, API-compatible
`proc-macro-error3` package and enables its Syn 2 support. Each `src/lib.rs`
also gives the replacement the private crate alias its attribute macro
expansion expects. The macro implementations are otherwise unchanged.
Trailing whitespace from the published tarballs is normalized.

Remove both patches when Tauri's stable runtime supports GTK 0.19 or later.
