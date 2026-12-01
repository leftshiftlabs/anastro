#!/usr/bin/env bash
# Signs the macOS anastroctl binaries in dist/ with the Left Shift Logical
# Developer ID Application certificate, notarizes them with Apple, and repacks
# their archives (.github/workflows/release.yml). Runs on the ctl-macos job
# after both release-ctl.sh builds. Apple can't staple a ticket to a bare
# binary, so Gatekeeper looks the notarization up online on first run. Takes
# the signing secrets listed in release-macos-signing.sh.
set -euo pipefail
read -r version _ < <(scripts/release-version.sh "${GITHUB_REF_NAME:?}")
targets=(aarch64-apple-darwin x86_64-apple-darwin)

work=$(mktemp -d)
trap 'signing_cleanup 2>/dev/null || true; rm -rf "$work"' EXIT
# shellcheck source=scripts/release-macos-signing.sh
. scripts/release-macos-signing.sh

mkdir "$work/notarize"
for target in "${targets[@]}"; do
  stage=$work/$target
  mkdir "$stage"
  tar -xpzf "dist/anastroctl-$version-$target.tar.gz" -C "$stage"
  codesign --sign "$identity" --keychain "$keychain" --options runtime --timestamp \
    --identifier dev.anastro.anastroctl --force "$stage/anastroctl"
  check_team "$stage/anastroctl"
  cp "$stage/anastroctl" "$work/notarize/anastroctl-$target"
done
ditto -c -k "$work/notarize" "$work/notarize.zip"
notarize "$work/notarize.zip"

for target in "${targets[@]}"; do
  stage=$work/$target
  if [ "${target%%-*}" = "$(uname -m | sed s/arm64/aarch64/)" ]; then
    printed=$("$stage/anastroctl" --version)
    if [ "$printed" != "anastroctl $version" ]; then
      echo "signed $target printed \"$printed\", expected \"anastroctl $version\"" >&2
      exit 1
    fi
  fi
  COPYFILE_DISABLE=1 tar --uid 0 --gid 0 --no-mac-metadata \
    -czf "dist/anastroctl-$version-$target.tar.gz" -C "$stage" anastroctl LICENSE LICENSE-EXCEPTION.md
  tar -tvzf "dist/anastroctl-$version-$target.tar.gz"
done
