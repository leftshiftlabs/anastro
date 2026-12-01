#!/usr/bin/env bash
# Signs the macOS anastroctl binaries in dist/ with the Left Shift Logical
# Developer ID Application certificate, notarizes them with Apple, and repacks
# their archives (.github/workflows/release.yml). Runs on the ctl-macos job
# after both release-ctl.sh builds. Apple can't staple a ticket to a bare
# binary, so Gatekeeper looks the notarization up online on first run.
#
# Takes, from the release environment:
#   APPLE_DEVELOPER_ID_P12       base64 of a .p12 holding the certificate and its key
#   APPLE_DEVELOPER_ID_PASSWORD  the .p12's password
#   APPLE_NOTARY_KEY             an App Store Connect API key (.p8 contents)
#   APPLE_NOTARY_KEY_ID          its key ID
#   APPLE_NOTARY_ISSUER_ID       its issuer ID
set -euo pipefail
team=KNBPD99JQM
: "${APPLE_DEVELOPER_ID_P12:?}" "${APPLE_DEVELOPER_ID_PASSWORD:?}"
: "${APPLE_NOTARY_KEY:?}" "${APPLE_NOTARY_KEY_ID:?}" "${APPLE_NOTARY_ISSUER_ID:?}"
if [ "$(uname -s)" != Darwin ]; then
  echo "sign the macOS binaries on a macOS runner" >&2
  exit 1
fi
read -r version _ < <(scripts/release-version.sh "${GITHUB_REF_NAME:?}")
targets=(aarch64-apple-darwin x86_64-apple-darwin)

work=$(mktemp -d)
keychain=$work/release.keychain-db
original_keychains=$(security list-keychains -d user | tr -d '"')
cleanup() {
  # shellcheck disable=SC2086
  security list-keychains -d user -s $original_keychains || true
  security delete-keychain "$keychain" 2>/dev/null || true
  rm -rf "$work"
}
trap cleanup EXIT

keychain_password=$(openssl rand -hex 32)
security create-keychain -p "$keychain_password" "$keychain"
security set-keychain-settings -lut 3600 "$keychain"
security unlock-keychain -p "$keychain_password" "$keychain"
printf '%s' "$APPLE_DEVELOPER_ID_P12" | base64 -D >"$work/id.p12"
security import "$work/id.p12" -k "$keychain" -f pkcs12 -P "$APPLE_DEVELOPER_ID_PASSWORD" -T /usr/bin/codesign
rm "$work/id.p12"
security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$keychain_password" "$keychain" >/dev/null
# shellcheck disable=SC2086
security list-keychains -d user -s "$keychain" $original_keychains
identity=$(security find-identity -v -p codesigning "$keychain" |
  awk -v team="($team)" '/Developer ID Application:/ && index($0, team) { print $2; exit }')
if [ -z "$identity" ]; then
  echo "the .p12 has no Developer ID Application identity for team $team" >&2
  exit 1
fi

mkdir "$work/notarize"
for target in "${targets[@]}"; do
  archive=dist/anastroctl-$version-$target.tar.gz
  stage=$work/$target
  mkdir "$stage"
  tar -xpzf "$archive" -C "$stage"
  codesign --sign "$identity" --keychain "$keychain" --options runtime --timestamp \
    --identifier dev.anastro.anastroctl --force "$stage/anastroctl"
  codesign --verify --strict --verbose=2 "$stage/anastroctl"
  details=$(codesign --display --verbose=2 "$stage/anastroctl" 2>&1)
  if ! grep -qx "TeamIdentifier=$team" <<<"$details"; then
    echo "$target was signed for the wrong team:" >&2
    echo "$details" >&2
    exit 1
  fi
  cp "$stage/anastroctl" "$work/notarize/anastroctl-$target"
done

printf '%s' "$APPLE_NOTARY_KEY" >"$work/notary.p8"
ditto -c -k "$work/notarize" "$work/notarize.zip"
result=$(xcrun notarytool submit "$work/notarize.zip" --key "$work/notary.p8" \
  --key-id "$APPLE_NOTARY_KEY_ID" --issuer "$APPLE_NOTARY_ISSUER_ID" --wait --output-format json)
echo "$result"
status=$(plutil -extract status raw - <<<"$result")
if [ "$status" != Accepted ]; then
  id=$(plutil -extract id raw - <<<"$result")
  xcrun notarytool log "$id" --key "$work/notary.p8" \
    --key-id "$APPLE_NOTARY_KEY_ID" --issuer "$APPLE_NOTARY_ISSUER_ID" || true
  echo "notarization finished as $status" >&2
  exit 1
fi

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
