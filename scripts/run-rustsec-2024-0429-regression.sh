#!/usr/bin/env bash

set -euo pipefail

if (($# != 0)); then
  echo "error: run-rustsec-2024-0429-regression.sh takes no arguments" >&2
  exit 2
fi

test_name=tests::rustsec_2024_0429_iterator_methods_keep_the_out_pointer
output=$(mktemp "${TMPDIR:-/tmp}/anastro-rustsec-2024-0429.XXXXXX")
trap 'rm -f -- "$output"' EXIT

cargo test --color never --locked --release --manifest-path desktop/Cargo.toml \
  --package anastro-glib-variant-str-iter-regression --lib -- \
  "$test_name" --exact 2>&1 | tee "$output"

if [[ $(grep -Fxc "running 1 test" "$output") -ne 1 ]]; then
  echo "error: the RUSTSEC-2024-0429 regression did not run exactly one test" >&2
  exit 1
fi
if [[ $(grep -Fxc "test $test_name ... ok" "$output") -ne 1 ]]; then
  echo "error: the named RUSTSEC-2024-0429 regression did not pass exactly once" >&2
  exit 1
fi
if [[ $(grep -Ec '^test result: ok\. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in .+$' "$output") -ne 1 ]]; then
  echo "error: the RUSTSEC-2024-0429 regression summary did not report exactly one passing test" >&2
  exit 1
fi

echo "RUSTSEC-2024-0429 optimized regression: exactly one named test passed"
