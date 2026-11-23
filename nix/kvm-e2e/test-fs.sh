# shellcheck shell=bash
# The workspace filesystem's machine-side operations in the KVM lane (§13.5,
# §13.11, §14.7), sourced by test.sh once m1 has been restored and before the
# machines are destroyed: Fs.Diff and reads of snapshots, on the machine's
# host with its mount and, the machine stopped, under read-only leases;
# .dwfs.toml's exclusions kept out of snapshots; [[rebuild]] hooks after a
# boot only when their lockfiles changed, and again after a restore, with
# the [[service]]s started each time.
# shellcheck disable=SC2154 # c, client, one and two are test.sh's.

# Unreleased read-only leases, from the catalog.
ro_leases() {
  on runuser -u postgres -- psql -d anastro -tAc \
    "select count(*) from dwfs.leases where mode = 'ro' and released_at is null"
}
cycle() {
  ctl machine spin-down "$1"
  wait_for 120 "$1 stopped" sh -c "[ \"\$(docker exec $c anastroctl --anastroconfig $client machine get $1 | awk '\$1 == \"state\" { print \$2 }')\" = stopped ]"
  if [ "${2:-}" != stay ]; then
    ctl machine resume "$1"
    wait_for 180 "$1 running" sh -c "docker exec $c anastroctl --anastroconfig $client machine get $1 | grep -q '^state  *running'"
  fi
}
service_runs() { ctl machine exec "$1" --no-commit 'pgrep -f root/beat'; }

step "fs diff: two snapshots compared on the machine's host, with its mount (§13.11)"
run ctl machine diff "$one" "$two"
expect 0 "$code" "fs diff ($err)"
contains "--- a/version" "$out" "the diff"
contains "-one" "$out" "the diff"
contains "+two" "$out" "the diff"
run ctl machine diff --name-status "$one" "$two"
contains "$(printf 'M\tversion')" "$out" "fs diff --name-status"

step "fs cat and fs ls read a snapshot"
expect one "$(ctl machine cat "$one" version)" "version at $one"
listing=$(ctl machine ls "$two")
contains version "$listing" "fs ls"
contains src/ "$listing" "fs ls"

step ".dwfs.toml: excluded and regenerable paths live in the guest, never in a snapshot (§13.5)"
toml=$(base64 <<'EOF' | tr -d '\n'
format = 1

[exclude]
add = ["coverage/"]

[[rebuild]]
name = "deps"
when = ["deps.lock"]
run  = "mkdir -p node_modules && cp deps.lock node_modules/built && echo ran >> /root/rebuilds"

[[service]]
name = "beat"
run  = "while :; do date +%s > /root/beat; sleep 1; done"
EOF
)
# Synced, so the engine has the rules before anything they exclude exists.
run ctl machine exec m1 --no-commit "echo $toml | base64 -d > /workspace/.dwfs.toml && sync /workspace/.dwfs.toml"
expect 0 "$code" "writing .dwfs.toml ($err)"
run ctl machine exec m1 'cd /workspace && echo v1 > deps.lock && mkdir -p node_modules coverage && echo dep > node_modules/dep.js && echo cov > coverage/lcov && echo kept > kept.txt'
expect 0 "$code" "writing the files ($err)"
three=$(fs_of fs_after "$err")
run ctl machine diff --name-status "$one" "$three"
for p in .dwfs.toml deps.lock kept.txt; do
  contains "$(printf 'A\t%s' "$p")" "$out" "what $three added"
done
if grep -qE 'node_modules|coverage' <<<"$out"; then fail "local paths in the diff: $out"; fi
listing=$(ctl machine ls "$three")
if grep -qE 'node_modules|coverage' <<<"$listing"; then fail "local paths in $three: $listing"; fi
run ctl machine exec m1 --no-commit 'cat /workspace/node_modules/dep.js /workspace/coverage/lcov'
expect "$(printf 'dep\ncov')" "$out" "the local layer, live"

step "fs diff of a stopped machine: its host reads under read-only leases, and lets them go"
cycle m1 stay
wait_for 60 "$three portable" sh -c "docker exec $c anastroctl --anastroconfig $client machine history m1 | grep -q '^$three  *portable'"
run ctl machine diff "$one" "$three"
expect 0 "$code" "fs diff of a stopped machine ($err)"
contains "+kept" "$out" "the diff"
expect 0 "$(ro_leases)" "read-only leases left"
expect one "$(ctl machine cat "$one" version)" "version at $one, stopped"
cache=/var/lib/anastro-vms/dwfs/diffs
[ -n "$(on find "$cache" -type f)" ] || fail "no cached diffs in $cache"
if on grep -rq kept.txt "$cache"; then fail "a cached diff in plaintext"; fi

step "a boot runs the [[rebuild]] hook and starts the [[service]] (§13.5)"
ctl machine resume m1
wait_for 180 "m1 running" sh -c "docker exec $c anastroctl --anastroconfig $client machine get m1 | grep -q '^state  *running'"
run ctl machine exec m1 --no-commit 'cat /workspace/node_modules/built; wc -l < /root/rebuilds'
expect "$(printf 'v1\n1')" "$out" "the hook's output, before the first command ($err)"
wait_for 60 "the beat service" service_runs m1

step "the next boot on the branch skips the hook: its lockfile hasn't changed"
cycle m1
run ctl machine exec m1 --no-commit 'cat /workspace/node_modules/built; wc -l < /root/rebuilds'
expect "$(printf 'v1\n1')" "$out" "the hook didn't run again ($err)"
wait_for 60 "the beat service, started again" service_runs m1

step "a restore runs the hook on the new branch's fresh local layer, and restarts the service (§14.7)"
run ctl machine exec m1 'echo v2 > /workspace/deps.lock'
four=$(fs_of fs_after "$err")
run ctl machine diff --name-status "$three" "$four"
expect "$(printf 'M\tdeps.lock')" "$out" "what $four changed (node_modules and .dwfs are local)"
run ctl machine diff "$three" "$four"
contains "+v2" "$out" "the diff"
ctl machine restore m1 "$three"
wait_for 180 "m1 remounted at $three" sh -c "docker exec $c anastroctl --anastroconfig $client machine exec m1 --no-commit 'cat /workspace/deps.lock' 2>/dev/null | grep -qx v1"
run ctl machine exec m1 --no-commit 'cat /workspace/node_modules/built; wc -l < /root/rebuilds; ls /workspace/coverage 2>/dev/null || echo no-coverage'
expect "$(printf 'v1\n2\nno-coverage')" "$out" "the hook again, on a local layer without what the old one had"
wait_for 60 "the beat service after the restore" service_runs m1
