#!/bin/sh
# Cargo's runner for this workspace's binaries (.cargo/config.toml). A test
# binary runs only once at a time against a given DATABASE_URL: #[sqlx::test]
# names each test's database after the test's path and drops any database of
# that name before making its own, so the same tests run from two checkouts
# or sessions against one Postgres would drop each other's databases mid-test.
# A second run waits for the first. Everything else just runs.
set -eu

# Test binaries are `<name>-<16 hex digits>`; `cargo run`'s are just `<name>`.
name=$(basename "$1")
if [ -z "${DATABASE_URL:-}" ] || ! printf %s "$name" | grep -Eq -- '-[0-9a-f]{16}$'; then
  exec "$@"
fi
name=${name%-*}
dir=${TMPDIR:-/tmp}/anastro-sqlx-tests/$(printf %s "$DATABASE_URL" | cksum | cut -d ' ' -f 1)
mkdir -p "$dir"

exec perl -e '
  use Fcntl qw(:flock);
  my $lock = shift;
  $^F = 1023; # keep the lock across exec
  open(my $fh, ">>", $lock) or die "$lock: $!\n";
  unless (flock($fh, LOCK_EX | LOCK_NB)) {
    print STDERR "waiting for another run of these tests against the same database to finish ($lock)\n";
    flock($fh, LOCK_EX) or die "$lock: $!\n";
  }
  exec { $ARGV[0] } @ARGV or die "$ARGV[0]: $!\n";
' "$dir/$name.lock" "$@"
