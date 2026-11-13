#!/usr/bin/env bash

set -euo pipefail

script_dir=${BASH_SOURCE[0]%/*}
repo_root=$(cd -- "$script_dir/.." && pwd -P)
exec /usr/bin/env -i LC_ALL=C PATH=/usr/bin:/bin \
  /usr/bin/ruby "$repo_root/scripts/check-github-actions.rb" "$repo_root"
