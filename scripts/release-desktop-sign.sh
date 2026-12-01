#!/usr/bin/env bash
# Signs the Anastro.app that release-desktop.sh built with the Left Shift
# Logical Developer ID Application certificate and the hardened runtime,
# notarizes and staples it, then packages, signs, notarizes, and staples
# dist/anastro-desktop-<version>-universal-apple-darwin.dmg
# (.github/workflows/release.yml). Takes the signing secrets listed in
# release-macos-signing.sh.
set -euo pipefail
read -r version _ < <(scripts/release-version.sh "${GITHUB_REF_NAME:?}")
app=desktop/target/universal-apple-darwin/release/bundle/macos/Anastro.app
dmg=dist/anastro-desktop-$version-universal-apple-darwin.dmg

work=$(mktemp -d)
trap 'signing_cleanup 2>/dev/null || true; rm -rf "$work"' EXIT
# shellcheck source=scripts/release-macos-signing.sh
. scripts/release-macos-signing.sh

codesign --sign "$identity" --keychain "$keychain" --options runtime --timestamp \
  --entitlements desktop/Entitlements.plist --force "$app"
check_team "$app"
ditto -c -k --keepParent "$app" "$work/app.zip"
notarize "$work/app.zip"
xcrun stapler staple "$app"
xcrun stapler validate "$app"
spctl --assess --type execute --verbose=2 "$app"

mkdir "$work/dmg"
ditto "$app" "$work/dmg/Anastro.app"
ln -s /Applications "$work/dmg/Applications"
mkdir -p dist
# hdiutil sometimes fails with "Resource busy" on hosted runners.
for attempt in 1 2 3 4 5; do
  if hdiutil create -volname Anastro -srcfolder "$work/dmg" -fs HFS+ -format UDZO -ov "$dmg"; then
    break
  fi
  if [ "$attempt" = 5 ]; then
    exit 1
  fi
  sleep $((attempt * 5))
done
codesign --sign "$identity" --keychain "$keychain" --timestamp --force "$dmg"
check_team "$dmg"
notarize "$dmg"
xcrun stapler staple "$dmg"
xcrun stapler validate "$dmg"
spctl --assess --type open --context context:primary-signature --verbose=2 "$dmg"
