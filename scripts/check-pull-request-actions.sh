#!/bin/sh

set -eu

script_dir=${0%/*}
repo_root=$(CDPATH= cd -- "$script_dir/.." && /bin/pwd -P)
event_path=${GITHUB_EVENT_PATH:?GITHUB_EVENT_PATH is required}

/usr/bin/env -i LC_ALL=C.UTF-8 PATH=/usr/bin:/bin \
  /usr/bin/ruby "$repo_root/scripts/test-check-github-actions.rb"
# Mark the PR suite so its wrapper regression does not recursively invoke itself.
/usr/bin/env -i ANASTRO_PR_WORKFLOW_WRAPPER=1 LC_ALL=C.UTF-8 PATH=/usr/bin:/bin \
  /usr/bin/ruby "$repo_root/scripts/test-pull-request-actions.rb"
exec /usr/bin/env -i LC_ALL=C.UTF-8 PATH=/usr/bin:/bin \
  /usr/bin/ruby "$repo_root/scripts/check-pull-request-actions.rb" "$repo_root" "$event_path"
