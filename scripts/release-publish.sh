#!/usr/bin/env bash
# Publishes the signed images and the anastroctl archives in dist/ as the GitHub
# release for the pushed tag, with a SHA256SUMS over every asset.
set -euo pipefail
tag=${GITHUB_REF_NAME:?}
read -r version _ < <(scripts/release-version.sh "$tag")
(cd dist && sha256sum -- * >SHA256SUMS)
notes="Install: boot \`anastro-$version-<arch>.iso\` (docs: https://docs.anastro.dev/start/quickstart/).
Install anastroctl: \`brew install leftshiftlabs/leftshiftlabs/anastroctl\`, or download \`anastroctl-$version-<target>.tar.gz\` for
x86_64-unknown-linux-musl, aarch64-unknown-linux-musl, aarch64-apple-darwin or x86_64-apple-darwin and put \`anastroctl\`
on your PATH. The macOS binaries are signed with Left Shift Logical's Developer ID and notarized by Apple.
Desktop app (macOS): \`brew install --cask leftshiftlabs/leftshiftlabs/anastro-desktop\`, or open
\`anastro-desktop-$version-universal-apple-darwin.dmg\`. It's signed and notarized too.
Upgrade: \`anastroctl cluster upgrade --release $tag\` (docs: https://docs.anastro.dev/operate/upgrades/).

Images are signed with the Anastro project's Secure Boot keys. Verify an asset's build provenance with
\`gh attestation verify <file> --repo leftshiftlabs/anastro\`."
gh release create "$tag" dist/* --verify-tag --title "$tag" --notes "$notes" --generate-notes
