#!/usr/bin/env bash

set -euo pipefail

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
exec ruby "$repo_root/scripts/check-github-actions.rb" "$repo_root"
