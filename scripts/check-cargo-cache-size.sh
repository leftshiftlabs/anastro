#!/usr/bin/env bash

set -euo pipefail

cargo_home=${CARGO_HOME:-"$HOME/.cargo"}
limit_kib=$((2 * 1024 * 1024))
total_kib=0

for path in "$cargo_home/registry" "$cargo_home/git"; do
  [[ -e "$path" ]] || continue
  read -r size_kib _ < <(du -sk -- "$path")
  total_kib=$((total_kib + size_kib))
done

if ((total_kib > limit_kib)); then
  echo "error: Cargo registry/git cache is ${total_kib} KiB; limit is ${limit_kib} KiB" >&2
  exit 1
fi

echo "Cargo registry/git cache: ${total_kib} KiB (limit ${limit_kib} KiB)"
