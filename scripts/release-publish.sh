#!/usr/bin/env bash
# Publishes the signed artifacts in dist/ as the GitHub release for the pushed
# tag, with a SHA256SUMS over every asset.
set -euo pipefail
tag=${GITHUB_REF_NAME:?}
read -r version _ < <(scripts/release-version.sh "$tag")
(cd dist && sha256sum -- * >SHA256SUMS)
notes="Install: boot \`anastro-$version-<arch>.iso\` (docs: https://docs.anastro.dev/start/quickstart/).
Upgrade: \`anastroctl cluster upgrade --release $tag\` (docs: https://docs.anastro.dev/operate/upgrades/).

Images are signed with the Anastro project's Secure Boot keys. Verify an asset's build provenance with
\`gh attestation verify <file> --repo leftshiftlabs/anastro\`."
gh release create "$tag" dist/* --verify-tag --title "$tag" --notes "$notes" --generate-notes
