name="$(basename "$0")"
if [ "$name" = commit-msg ]; then
  '@helper@' trailers "$1" || exit $?
fi
# Keep the repository's existing hooks, including their failures and output.
directory="$(git rev-parse --git-common-dir)" || exit $?
hook="$directory/hooks/$name"
if [ -x "$hook" ]; then exec "$hook" "$@"; fi
