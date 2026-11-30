#!/usr/bin/env bash
# Checks that each non-merge commit in a pull request has a Signed-off-by
# trailer for its author's email, certifying the Developer Certificate of
# Origin (https://developercertificate.org/). Run on the pull request's merge
# commit with full history.

set -euo pipefail

if ! git rev-parse --quiet --verify 'HEAD^2' >/dev/null; then
  echo "HEAD is not a pull request merge commit; nothing to check."
  exit 0
fi

unsigned=0
for sha in $(git rev-list --no-merges 'HEAD^1..HEAD^2'); do
  email=$(git log -1 --format=%ae "$sha" | tr '[:upper:]' '[:lower:]')
  if ! git log -1 --format='%(trailers:key=Signed-off-by,valueonly)' "$sha" |
    tr '[:upper:]' '[:lower:]' | grep -qF "<$email>"; then
    echo "$sha has no Signed-off-by line for its author's email"
    unsigned=1
  fi
done

if [ "$unsigned" -ne 0 ]; then
  echo "Sign off each commit with 'git commit -s', or 'git rebase --signoff' for existing ones. See CONTRIBUTING.md."
  exit 1
fi
