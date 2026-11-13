#!/usr/bin/env bash
# Run on Linux with cargo-xwin, cargo-tauri, NSIS, GCC, Clang and LLD on PATH.
# Tauri's Linux CLI also requires pkg-config and appindicator metadata to bundle.
# From the repo root with Nix:
# nix-shell nix/desktop-windows-shell.nix --run 'bash desktop/build-windows.sh'
set -euo pipefail
cd "$(dirname "$0")"
export RUSTUP_TOOLCHAIN=stable
export CARGO_INCREMENTAL=0
if ! pkg-config --exists ayatana-appindicator3-0.1 && ! pkg-config --exists appindicator3-0.1; then
  echo "Tauri's Linux CLI needs appindicator development files and pkg-config to bundle, including for Windows." >&2
  exit 1
fi
rustup toolchain install stable --profile minimal --target x86_64-pc-windows-msvc
cargo tauri build --runner cargo-xwin --target x86_64-pc-windows-msvc --bundles nsis "$@"
