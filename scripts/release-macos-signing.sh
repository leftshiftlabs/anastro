# Sourced by release-ctl-sign.sh and release-desktop-sign.sh on the macOS
# release jobs. Imports the Developer ID Application certificate into a
# temporary keychain, sets $identity, and defines notarize. Takes, from the
# release environment:
#   APPLE_DEVELOPER_ID_P12       base64 of a .p12 holding the certificate and its key
#   APPLE_DEVELOPER_ID_PASSWORD  the .p12's password
#   APPLE_NOTARY_KEY             an App Store Connect API key (.p8 contents)
#   APPLE_NOTARY_KEY_ID          its key ID
#   APPLE_NOTARY_ISSUER_ID       its issuer ID
# The caller sets -euo pipefail and owns $work, a private temporary directory
# that its EXIT trap removes after calling signing_cleanup.
team=KNBPD99JQM
: "${APPLE_DEVELOPER_ID_P12:?}" "${APPLE_DEVELOPER_ID_PASSWORD:?}"
: "${APPLE_NOTARY_KEY:?}" "${APPLE_NOTARY_KEY_ID:?}" "${APPLE_NOTARY_ISSUER_ID:?}"
: "${work:?}"
if [ "$(uname -s)" != Darwin ]; then
  echo "sign macOS releases on a macOS runner" >&2
  exit 1
fi

keychain=$work/release.keychain-db
original_keychains=$(security list-keychains -d user | tr -d '"')
signing_cleanup() {
  # shellcheck disable=SC2086
  security list-keychains -d user -s $original_keychains || true
  security delete-keychain "$keychain" 2>/dev/null || true
}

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
printf '%s' "$APPLE_NOTARY_KEY" >"$work/notary.p8"

# Fails unless the signature on $1 is valid and belongs to $team.
check_team() {
  codesign --verify --deep --strict --verbose=2 "$1"
  local details
  details=$(codesign --display --verbose=2 "$1" 2>&1)
  if ! grep -qx "TeamIdentifier=$team" <<<"$details"; then
    echo "$1 was signed for the wrong team:" >&2
    echo "$details" >&2
    exit 1
  fi
}

# Submits $1 (a .zip or .dmg) to Apple's notary service and waits.
notarize() {
  local result status id
  result=$(xcrun notarytool submit "$1" --key "$work/notary.p8" \
    --key-id "$APPLE_NOTARY_KEY_ID" --issuer "$APPLE_NOTARY_ISSUER_ID" --wait --output-format json)
  echo "$result"
  status=$(plutil -extract status raw - <<<"$result")
  if [ "$status" != Accepted ]; then
    id=$(plutil -extract id raw - <<<"$result")
    xcrun notarytool log "$id" --key "$work/notary.p8" \
      --key-id "$APPLE_NOTARY_KEY_ID" --issuer "$APPLE_NOTARY_ISSUER_ID" || true
    echo "notarization of $1 finished as $status" >&2
    exit 1
  fi
}
