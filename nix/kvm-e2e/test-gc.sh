# The KVM end-to-end lane's GC checks (§13.12), sourced by test.sh once its
# machines are gone, with its helpers and $project: a machine commits a base,
# a pinned snapshot and one more; another is made --from the base; the first
# is destroyed. GC passes asked for with `anastroctl cluster fs gc --now` (the lane's
# grace and delete_after are 20s) tombstone, then delete, the packs and the
# snapshot only the destroyed machine's retired branch had; and on a runner
# with nothing cached, the fork's head and history and the pinned snapshot
# still read back from the store.

psql() { on runuser -u postgres -- psql -d anastro -tAc "$1"; }
# `portable <machine> <snapshot>`: until it's uploaded.
portable() {
  wait_for 60 "$2 portable" sh -c "docker exec $c anastroctl --anastroconfig $client machine history $1 | grep -q '^$2  *portable'"
}
running() {
  wait_for 180 "$1 running" sh -c "docker exec $c anastroctl --anastroconfig $client machine get $1 | grep -q '^state  *running'"
}
gc_now() { ctl cluster fs gc --now --timeout 3m; }
sum() { echo "sha256sum /workspace/$1 | cut -d' ' -f1"; }

step "GC: a machine commits a base, a pinned snapshot, then one more"
ctl --org e2e machine create --project "$project" --name g1 --cpus 1 --memory 512MiB --disk 2GiB >/dev/null
running g1
run ctl machine exec g1 "head -c 2097152 /dev/urandom > /workspace/shared && echo base > /workspace/base && $(sum shared)"
expect 0 "$code" "writing the base"
shared_sum=$out
base=$(fs_of fs_after "$err")
run ctl machine exec g1 "head -c 2097152 /dev/urandom > /workspace/pinned && $(sum pinned)"
expect 0 "$code" "writing the pinned file"
pinned_sum=$out
pinned=$(fs_of fs_after "$err")
[ -n "$base" ] && [ -n "$pinned" ] || fail "no snapshots: $base, $pinned"
g1_ws=$(machine_field g1 workspace)
g1_branch=$(machine_field g1 branch)
org=$(psql "select org_id from dwfs.workspaces where id = '$g1_ws'")
[ -n "$org" ] || fail "no org for workspace $g1_ws"
# Pins have no CLI yet: a user's pin, as the catalog keeps it (§13.11).
psql "insert into dwfs.pins (snapshot_id, owner, note) values ('$pinned', 'user:e2e', 'test-gc.sh')" >/dev/null
portable g1 "$pinned"
before=$(store_keys "o/$org/packs/" | sort)
run ctl machine exec g1 "head -c 2097152 /dev/urandom > /workspace/gone"
expect 0 "$code" "writing the last file"
gone=$(fs_of fs_after "$err")
portable g1 "$gone"
gone_at=$(date +%s)
gone_packs=$(comm -13 <(echo "$before") <(store_keys "o/$org/packs/" | sort))
[ -n "$gone_packs" ] || fail "the last commit uploaded no packs"
echo "packs only $gone reaches: $(wc -l <<<"$gone_packs" | tr -d ' ')"
store_keys "o/$org/snap/" | grep -qx "o/$org/snap/$gone" || fail "no snapshot object for $gone"

step "GC: a machine made --from the base, with history of its own"
ctl --org e2e machine create --project "$project" --name g2 --cpus 1 --memory 512MiB --disk 2GiB --from "$base" >/dev/null
running g2
run ctl machine exec g2 "cat /workspace/base && $(sum shared) && ls /workspace"
expect 0 "$code" "reading the fork"
expect "$(printf 'base\n%s\nbase\nshared' "$shared_sum")" "$out" "the fork's files"
run ctl machine exec g2 'echo v1 > /workspace/version'
g2_v1=$(fs_of fs_after "$err")
run ctl machine exec g2 'echo v2 > /workspace/version'
g2_v2=$(fs_of fs_after "$err")
[ -n "$g2_v1" ] && [ -n "$g2_v2" ] || fail "g2's commits: $g2_v1, $g2_v2"
portable g2 "$g2_v2"

step "GC: the first machine is destroyed, and its branch retired"
ctl machine delete g1
wait_for 120 "g1 gone" sh -c "docker exec $c anastroctl --anastroconfig $client machine get g1 2>&1 | grep -q 'no machine named'"
wait_for 60 "g1's branch retired" sh -c "[ \"\$(docker exec $c runuser -u postgres -- psql -d anastro -tAc \"select retired_at is not null from dwfs.branches where id = '$g1_branch'\")\" = t ]"
wait_for 120 "g1's leases released" sh -c "[ \"\$(docker exec $c runuser -u postgres -- psql -d anastro -tAc \"select count(*) from dwfs.leases where workspace_id = '$g1_ws' and released_at is null\")\" = 0 ]"

step "a GC pass tombstones what only the retired branch reached, and keeps it for delete_after"
left=$((gone_at + 25 - $(date +%s)))
[ "$left" -le 0 ] || sleep "$left"
run gc_now
echo "$out"
expect 0 "$code" "fs gc --now: $err"
keys=$(store_keys "o/$org/packs/")
for p in $gone_packs; do
  contains "tombstoned pack ${p##*/}" "$out" "the first pass"
  grep -qx "$p" <<<"$keys" || fail "$p was deleted before delete_after"
done

step "after delete_after, the next pass deletes those packs and the snapshot"
sleep 25
run gc_now
echo "$out"
expect 0 "$code" "fs gc --now: $err"
keys=$(store_keys "o/$org/packs/")
for p in $gone_packs; do
  contains "deleted pack ${p##*/}" "$out" "the second pass"
  ! grep -qx "$p" <<<"$keys" || fail "$p is still in the store"
done
[ -n "$keys" ] || fail "the store has no packs left"
contains "deleted snapshot $gone" "$out" "the second pass"
snaps=$(store_keys "o/$org/snap/")
! grep -qx "o/$org/snap/$gone" <<<"$snaps" || fail "$gone's snapshot object is still in the store"
for s in "$base" "$pinned" "$g2_v1" "$g2_v2"; do
  grep -qx "o/$org/snap/$s" <<<"$snaps" || fail "GC deleted $s's snapshot object"
done
[ "$(psql "select count(*) from dwfs.snapshots where id = '$gone'")" = 0 ] || fail "$gone is still in the catalog"

step "the runner forgets everything it held, so what's live is read from the store"
ctl machine spin-down g2
wait_for 120 "g2 stopped" sh -c "[ \"\$(docker exec $c anastroctl --anastroconfig $client machine get g2 | awk '\$1 == \"state\" { print \$2 }')\" = stopped ]"
wait_for 60 "dwfsd's mounts gone" sh -c "[ \"\$(docker exec $c curl -sf --unix-socket /run/anastro-dwfsd/dwfsd.sock http://dwfsd/v1/mounts)\" = '[]' ]"
on sh -c 'rm -rf /var/lib/anastro-vms/dwfs/*'
on systemctl restart anastro-dwfsd.service
wait_for 60 "dwfsd" active anastro-dwfsd.service

step "the fork's head, after spin-down and resume"
ctl machine resume g2
running g2
run ctl machine exec g2 "cat /workspace/base /workspace/version && $(sum shared)"
expect 0 "$code" "reading g2"
expect "$(printf 'base\nv2\n%s' "$shared_sum")" "$out" "g2's files"

step "its history: an earlier snapshot restores"
ctl machine restore g2 "$g2_v1"
wait_for 180 "g2 remounted at $g2_v1" sh -c "docker exec $c anastroctl --anastroconfig $client machine exec g2 --no-commit 'cat /workspace/version' 2>/dev/null | grep -qx v1"
run ctl machine exec g2 --no-commit "$(sum shared)"
expect "$shared_sum" "$out" "the shared file at $g2_v1"

step "the pinned snapshot of the destroyed machine: a machine made --from it"
ctl --org e2e machine create --project "$project" --name g3 --cpus 1 --memory 512MiB --disk 2GiB --from "$pinned" >/dev/null
running g3
run ctl machine exec g3 "$(sum shared) && $(sum pinned) && ls /workspace"
expect 0 "$code" "reading g3"
expect "$(printf '%s\n%s\nbase\npinned\nshared' "$shared_sum" "$pinned_sum")" "$out" "g3's files"

step "GC: the machines go"
psql "delete from dwfs.pins where snapshot_id = '$pinned'" >/dev/null
for m in g2 g3; do
  ctl machine delete "$m"
done
for m in g2 g3; do
  wait_for 120 "$m gone" sh -c "docker exec $c anastroctl --anastroconfig $client machine get $m 2>&1 | grep -q 'no machine named'"
done
wait_for 60 "no Cloud Hypervisor units" sh -c "[ -z \"\$(docker exec $c systemctl list-units --plain --no-legend 'anastro-vm-*')\" ]"
