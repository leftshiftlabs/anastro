#!/usr/bin/env bash
# Builds the unsigned universal (Apple silicon and Intel) Anastro.app for the
# pushed tag (.github/workflows/release.yml). release-desktop-sign.sh then
# signs and notarizes it and packages the .dmg.
set -euo pipefail
tauri_cli=2.9.4
if [ "$(uname -s)" != Darwin ]; then
  echo "build the desktop app on a macOS runner" >&2
  exit 1
fi
read -r version _ < <(scripts/release-version.sh "${GITHUB_REF_NAME:?}")
conf=$(plutil -extract version raw desktop/tauri.conf.json)
crate=$(sed -n '/^\[package\]/,/^\[/s/^version = "\(.*\)"$/\1/p' desktop/Cargo.toml)
if [ "$conf" != "$version" ] || [ "$crate" != "$version" ]; then
  echo "desktop version $conf (tauri.conf.json) / $crate (Cargo.toml) doesn't match $version" >&2
  exit 1
fi
if [ -n "$(git status --porcelain)" ]; then
  echo "the checkout has changes; releases build only committed sources" >&2
  exit 1
fi

rustup target add aarch64-apple-darwin x86_64-apple-darwin
tools=$(mktemp -d)
cargo install tauri-cli --locked --version "$tauri_cli" --root "$tools"
export PATH=$tools/bin:$PATH
(cd desktop && cargo tauri build --target universal-apple-darwin --bundles app --ci)

app=desktop/target/universal-apple-darwin/release/bundle/macos/Anastro.app
archs=$(lipo -archs "$app/Contents/MacOS/anastro")
if [ "$archs" != "x86_64 arm64" ]; then
  echo "$app has architectures \"$archs\", expected \"x86_64 arm64\"" >&2
  exit 1
fi
bundled=$(plutil -extract CFBundleShortVersionString raw "$app/Contents/Info.plist")
if [ "$bundled" != "$version" ]; then
  echo "$app is version $bundled, expected $version" >&2
  exit 1
fi
