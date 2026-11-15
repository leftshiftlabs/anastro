#!/usr/bin/env bash

set -euo pipefail

repo_root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
shopt -s nullglob
checks=("$repo_root"/scripts/check-rustsec-*.sh)

if ((${#checks[@]} == 0)); then
  echo "error: no RustSec regression checks found" >&2
  exit 1
fi

for check in "${checks[@]}"; do
  if [[ ! -f "$check" || -L "$check" || ! -x "$check" ]]; then
    echo "error: RustSec regression check is not an executable regular file: $check" >&2
    exit 1
  fi

  echo "==> ${check#"$repo_root"/}"
  "$check"
done
