#!/usr/bin/env bash

set -euo pipefail

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$repo_root"

errors=0

fail() {
  printf 'workflow security: %s\n' "$*" >&2
  errors=$((errors + 1))
}

check_workflow_permissions() {
  local file=$1
  local scopes

  if ! grep -Eq '^permissions:[[:space:]]*$' "$file"; then
    fail "$file must declare top-level permissions"
    return
  fi

  scopes=$(
    awk '
      /^permissions:[[:space:]]*$/ { in_permissions = 1; next }
      in_permissions && /^[^[:space:]#]/ { exit }
      in_permissions && /^  [a-z-]+:/ { print }
    ' "$file"
  )

  if [[ "$scopes" != "  contents: read" ]]; then
    fail "$file top-level permissions must contain only contents: read"
  fi

  if grep -Eq '^[[:space:]]*permissions:[[:space:]]*(read-all|write-all)[[:space:]]*$' "$file"; then
    fail "$file must not use read-all or write-all permissions"
  fi

  if grep -Eq '^  pull_request(_target)?:' "$file" &&
    grep -Eq '^[[:space:]]+[a-z-]+:[[:space:]]*write([[:space:]#]|$)' "$file"; then
    fail "$file grants write permission in a workflow that runs pull request code"
  fi
}

check_uses_references() {
  local file=$1
  local line
  local line_number=0
  local reference
  local ref
  local version_comment_re='#[[:space:]]*[^[:space:]]+'

  while IFS= read -r line || [[ -n "$line" ]]; do
    line_number=$((line_number + 1))

    if [[ ! "$line" =~ ^[[:space:]-]*uses:[[:space:]]* ]]; then
      continue
    fi

    reference=$(printf '%s\n' "$line" | sed -E "s/^[[:space:]-]*uses:[[:space:]]*['\"]?([^'\"#[:space:]]+).*/\\1/")

    if [[ "$reference" == ./* ]]; then
      continue
    fi

    if [[ "$reference" == docker://* ]]; then
      if [[ ! "$reference" =~ @sha256:[0-9a-f]{64}$ ]]; then
        fail "$file:$line_number docker action must use an immutable sha256 digest"
      fi
      continue
    fi

    if [[ ! "$reference" =~ ^[^/@[:space:]]+/[^@[:space:]]+@([^@[:space:]]+)$ ]]; then
      fail "$file:$line_number has an unsupported uses reference: $reference"
      continue
    fi

    ref=${BASH_REMATCH[1]}
    if [[ ! "$ref" =~ ^[0-9a-f]{40}$ ]]; then
      fail "$file:$line_number action reference must be a full commit SHA: $reference"
      continue
    fi

    if [[ ! "$line" =~ $version_comment_re ]]; then
      fail "$file:$line_number pinned action needs an adjacent version comment"
    fi
  done < "$file"
}

check_container_images() {
  local file=$1
  local line
  local line_number=0
  local image

  while IFS= read -r line || [[ -n "$line" ]]; do
    line_number=$((line_number + 1))

    if [[ "$line" =~ ^[[:space:]]*image:[[:space:]]*([^[:space:]#]+) ]]; then
      image=${BASH_REMATCH[1]}
    elif [[ "$line" =~ ^[[:space:]]*container:[[:space:]]+([^[:space:]#]+) ]]; then
      image=${BASH_REMATCH[1]}
    else
      continue
    fi

    if [[ "$image" == "Dockerfile" || "$image" == ./* ]]; then
      continue
    fi

    if [[ ! "$image" =~ @sha256:[0-9a-f]{64}$ ]]; then
      fail "$file:$line_number container image must use an immutable sha256 digest: $image"
    fi
  done < "$file"
}

check_tool_versions() {
  local file=$1
  local setup_node_count
  local pinned_node_count
  local rust_toolchain_count
  local pinned_rust_count

  setup_node_count=$(grep -Ec 'uses:[[:space:]]*actions/setup-node@' "$file" || true)
  pinned_node_count=$(grep -Ec "^[[:space:]]+node-version:[[:space:]]*['\"]?[0-9]+\.[0-9]+\.[0-9]+['\"]?([[:space:]]*#.*)?$" "$file" || true)
  if [[ "$setup_node_count" -gt 0 && "$setup_node_count" -ne "$pinned_node_count" ]]; then
    fail "$file must pin every setup-node runtime to an exact major.minor.patch version"
  fi

  rust_toolchain_count=$(grep -Ec 'uses:[[:space:]]*dtolnay/rust-toolchain@' "$file" || true)
  pinned_rust_count=$(grep -Ec "^[[:space:]]+toolchain:[[:space:]]*['\"]?[0-9]+\.[0-9]+\.[0-9]+['\"]?([[:space:]]*#.*)?$" "$file" || true)
  if [[ "$rust_toolchain_count" -gt 0 && "$rust_toolchain_count" -ne "$pinned_rust_count" ]]; then
    fail "$file must pin every Rust toolchain to an exact major.minor.patch version"
  fi
}

check_high_risk_patterns() {
  local file=$1

  if grep -Eq '^  (pull_request_target|workflow_run):' "$file"; then
    fail "$file uses pull_request_target or workflow_run; add a narrowly scoped policy before enabling this trigger"
  fi

  if grep -En '^[^#]*[[:space:];|&(](curl|wget)([[:space:]]|$)' "$file" >/dev/null; then
    fail "$file downloads a script or binary; vendor it or add explicit checksum validation to this checker"
  fi

  if grep -En '^[^#]*docker[[:space:]]+pull[[:space:]]+[^[:space:]#]+' "$file" |
    grep -Ev '@sha256:[0-9a-f]{64}([[:space:]#]|$)' >/dev/null; then
    fail "$file pulls a container image without an immutable sha256 digest"
  fi
}

workflow_count=0
while IFS= read -r -d '' file; do
  workflow_count=$((workflow_count + 1))
  check_workflow_permissions "$file"
done < <(find .github/workflows -maxdepth 1 -type f \( -name '*.yml' -o -name '*.yaml' \) -print0)

if [[ "$workflow_count" -eq 0 ]]; then
  fail ".github/workflows contains no workflow files"
fi

while IFS= read -r -d '' file; do
  check_uses_references "$file"
  check_container_images "$file"
  check_tool_versions "$file"
  check_high_risk_patterns "$file"
done < <(
  find .github -type f \( -name '*.yml' -o -name '*.yaml' \) -print0
)

if [[ "$errors" -ne 0 ]]; then
  printf 'workflow security: %d error(s) found\n' "$errors" >&2
  exit 1
fi

printf 'workflow security: all checks passed\n'
