#!/usr/bin/env bash
# The KVM end-to-end lane's checks (§16.3), against the nodes e2e.sh booted:
# the operator, from inside node1, enrolls as the first admin, makes an org
# and a project, and takes a real machine through its life with anastroctl:
# create, bash (output, exit codes, env, failures, idempotency), terminal,
# signal, the disk and the workspace across spin-down and resume,
# a rollout rebooting the node, which saves the machine and restores it
# where it was, checkpoints, history, restore, a machine from a snapshot,
# destroy, and the host listing; then GC over the workspaces store
# (test-gc.sh), test-threads.sh has threads drive machines, and test-assistant.sh
# runs the assistant on its fake model; all on node1 while it's the
# cluster's only host. Then the worker-only node2 joins, and machines run
# there with their workspaces, and move between the two: gracefully, then
# live (a process in the machine counting on through each move, which a
# drain does too, a bash call streaming through the first and a terminal
# open through the second). Then a
# rollout reboots node2 drained, and the rebalance after takes its machines
# back off node1. Each step says what it checks; the first that fails stops
# it.
#
#   test.sh <node1 container> <node2 container>
set -euo pipefail

c=${1:?usage: test.sh <node1 container> <node2 container>}
c2=${2:?usage: test.sh <node1 container> <node2 container>}
client=/var/lib/operator/client.toml

on() { docker exec -i "$c" "$@"; }
on2() { docker exec -i "$c2" "$@"; }
ctl() { on anastroctl --anastroconfig "$client" "$@"; }

step() { printf '\n== %s\n' "$*" >&2; }
fail() {
  echo "FAIL: $*" >&2
  exit 1
}
# `wait_for <seconds> <what> <cmd...>`: until cmd succeeds.
wait_for() {
  local limit=$1 what=$2 i
  shift 2
  for ((i = 0; i < limit; i++)); do
    "$@" >/dev/null 2>&1 && return
    sleep 1
  done
  "$@" || fail "timed out after ${limit}s waiting for $what"
}
# `expect <want> <got> <what>`
expect() { [ "$2" = "$1" ] || fail "$3: expected $(printf %q "$1"), got $(printf %q "$2")"; }
contains() { grep -qF -- "$1" <<<"$2" || fail "$3: no $(printf %q "$1") in: $2"; }
# A command's exit code, with its stdout and stderr in $out and $err.
run() {
  local o e
  o=$(mktemp) e=$(mktemp)
  code=0
  "$@" >"$o" 2>"$e" || code=$?
  out=$(cat "$o") err=$(cat "$e")
  rm -f "$o" "$e"
}
active() { on systemctl is-active --quiet "$1"; }
machine_state() { ctl machine get "$1" | awk '$1 == "state" { print $2 }'; }
machine_field() { ctl machine get "$1" | awk -v f="$2" '$1 == f { print $2 }'; }
# `fs_of fs_after "$err"`: the snapshot a committing bash call reported.
fs_of() { sed -n "s/^$1 //p" <<<"$2"; }
# Whether `path` on the node is a mount point, and of what type.
fstype() { on findmnt -n -o FSTYPE --mountpoint "$1" || true; }
fstype2() { on2 findmnt -n -o FSTYPE --mountpoint "$1" || true; }
sql() { on runuser -u postgres -- psql -d anastro -tAc "$1"; }
vm_units2() { on2 systemctl list-units --plain --no-legend 'anastro-vm-*' | awk '{ print $1 }'; }
host_field() { ctl cluster host list | awk -v n="$1" -v f="$2" '$1 == n { print $f }'; }
# Unreleased leases on a workspace, from the catalog.
leases() {
  on runuser -u postgres -- psql -d anastro -tAc \
    "select count(*) from dwfs.leases where workspace_id = '$1' and released_at is null"
}
vm_units() { on systemctl list-units --plain --no-legend 'anastro-vm-*' | awk '{ print $1 }'; }
# The workspaces store e2e.sh chose: s3 (RustFS on the node), local, or
# garage (Garage on node1, read here with its own key, past the gateway).
store_kind=$(on cat /anastro-e2e/store 2>/dev/null || echo s3)
smoke=$(on cat /anastro-e2e/smoke 2>/dev/null || echo 0)
local_store=/var/lib/anastro-objects/workspaces
# `store_keys <prefix>`: the keys of the workspaces store's objects under a
# prefix ending in `/`, as the store's root credentials see them.
store_keys() {
  case "$store_kind" in
  local) on sh -c "cd $local_store 2>/dev/null && find '$1' -type f ! -name '*.tmp' 2>/dev/null" || true ;;
  s3)
    on env AWS_ACCESS_KEY_ID=anastro-e2e AWS_SECRET_ACCESS_KEY=insecure-e2e-workspaces AWS_REGION=us-east-1 \
      s5cmd --json --endpoint-url http://127.0.0.1:9000 ls "s3://workspaces/$1*" 2>/dev/null |
      jq -r '.key | sub("^s3://workspaces/"; "")' || true
    ;;
  garage)
    on sh -c 's=/run/anastro-secrets/storage/garage-workspaces
      AWS_ACCESS_KEY_ID=$(cat $s/garage_access_key_id) AWS_SECRET_ACCESS_KEY=$(cat $s/garage_secret_access_key) \
        AWS_REGION=garage s5cmd --json --endpoint-url http://127.0.0.1:3900 ls "s3://anastro-garage-workspaces/$1*"' sh "$1" 2>/dev/null |
      jq -r '.key | sub("^s3://anastro-garage-workspaces/"; "")' || true
    ;;
  esac
}

step "machined starts the converged node's services from its config"
for unit in postgresql anastro-apid anastro-schedd anastro-hostagent; do
  wait_for 180 "$unit" active "$unit.service"
done
if [ "$store_kind" = garage ]; then
  step "the storage node runs Garage and its gateway, which lays Garage out (§12.5)"
  for unit in anastro-garage anastro-objects; do
    wait_for 180 "$unit" active "$unit.service"
  done
  wait_for 120 "garage ready" sh -c "docker exec $c journalctl -u anastro-objects.service | grep -q 'garage is ready'"
fi
wait_for 60 "apid's health" on sh -c "curl -sf http://127.0.0.1:7443/healthz | jq -e '.database == \"ok\"'"

step "the operator enrolls as the first admin (§18.3)"
node_id=$(on cat /var/lib/anastro-node/iroh.id)
on mkdir -p /var/lib/operator /var/lib/anastro-bootstrap
on sh -c "printf 'current = \"e2e\"\n[contexts.e2e]\nnodes = [{ name = \"node1\", node_id = \"$node_id\", addrs = [\"127.0.0.1:7444\"] }]\n' > $client"
device=$(ctl account device id)
on sh -c "echo $device > /var/lib/anastro-bootstrap/admin"
wait_for 60 "cluster:admin" sh -c "docker exec $c anastroctl --anastroconfig $client whoami | grep -q cluster:admin"

step "a second device logs in, approved by the first (§18.3)"
laptop=/var/lib/operator/laptop/client.toml
on mkdir -p /var/lib/operator/laptop
on cp "$client" "$laptop"
on sh -c "anastroctl --anastroconfig $laptop login --name laptop > /tmp/login.out 2>&1; echo \$? > /tmp/login.code" &
waiter=$!
wait_for 30 "the laptop's join string" on grep -q 'anastro-device:' /tmp/login.out
join=$(on grep -o "anastro-device:[^' ]*" /tmp/login.out | head -1)
[[ "$join" =~ ^anastro-device:[0-9a-f]{64}\?name=laptop$ ]] || fail "invalid join string in /tmp/login.out: $join"
ctl account device approve "$join"
wait "$waiter"
expect 0 "$(on cat /tmp/login.code)" "anastroctl login"
contains "admin (cluster:admin)" "$(on anastroctl --anastroconfig "$laptop" whoami)" "the laptop's user"
contains laptop "$(ctl account device list)" "devices list"

step "the host agent registers its host, untainted on a one-node cluster (§2.3)"
wait_for 120 "node1 ready" sh -c "docker exec $c anastroctl --anastroconfig $client cluster host list | grep -E '^node1 +ready'"
hosts=$(ctl cluster host list)
echo "$hosts"
contains "node1" "$hosts" "hosts list"
taints=$(awk '$1 == "node1" { print $NF }' <<<"$hosts")
expect "-" "$taints" "node1's taints"

step "an org and a project"
ctl org create e2e >/dev/null
out=$(ctl --org e2e project create sandbox)
echo "$out"
project=$(sed -n 's/.*(\(.*\))$/\1/p' <<<"$out")
[ -n "$project" ] || fail "no project ID in: $out"

step "a machine boots on node1"
out=$(ctl --org e2e machine create --project "$project" --name m1 --cpus 1 --memory 512MiB --disk 2GiB --env GREETING=hello-e2e)
echo "$out"
wait_for 180 "m1 running" sh -c "docker exec $c anastroctl --anastroconfig $client machine get m1 | grep -q '^state  *running'"
ctl machine get m1
expect node1 "$(ctl machine get m1 | awk '$1 == "host" { print $2 }')" "m1's host"
expect 1 "$(vm_units | wc -l | tr -d ' ')" "Cloud Hypervisor units"

step "its workspace: dwfsd's FUSE mount on the host, shared at /workspace (§13.15)"
for unit in anastro-keyd anastro-dwfsd; do
  active "$unit.service" || fail "$unit isn't running"
done
# apid reaches keyd's admin socket (rekeys, org shreds, §13.13): it runs in keyd's group.
keyd_gid=$(on getent group anastro-keyd | cut -d: -f3)
apid_groups=$(on sh -c 'grep ^Groups: /proc/$(systemctl show -p MainPID --value anastro-apid)/status' | cut -d: -f2 | tr -s '\t' ' ')
contains " $keyd_gid " " $apid_groups " "apid's groups (anastro-keyd is $keyd_gid)"
contains nodev "$(on findmnt -n -o OPTIONS --mountpoint /var/lib/anastro-vms)" "the host VM storage mount options"
m1=$(machine_field m1 id)
ws1=$(machine_field m1 workspace)
[ -n "$ws1" ] || fail "m1 has no workspace: $(ctl machine get m1)"
contains fuse "$(fstype "/var/lib/anastro-vms/workspaces/$m1")" "m1's workspace on the host"
contains nodev "$(on findmnt -n -o OPTIONS --mountpoint "/var/lib/anastro-vms/workspaces/$m1")" "m1's host workspace mount options"
run ctl machine exec m1 'awk '\''$2 == "/workspace" { print $3 }'\'' /proc/mounts; pwd'
expect 0 "$code" "reading the guest's mounts"
expect "$(printf 'virtiofs\n/workspace')" "$out" "/workspace in the guest, and bash's directory"
run ctl machine exec m1 'awk '\''$2 == "/workspace" { print $4 }'\'' /proc/mounts'
expect 0 "$code" "reading the guest workspace's mount options"
contains nodev "$out" "the guest workspace mount options"

# `e2e.sh --smoke`: only what has broken a release before, in
# minutes: the services start, a machine boots and mounts its workspace, a
# checkpoint reaches the store, and a restore brings its files back.
if [ "$smoke" = 1 ]; then
  step "smoke: committing calls checkpoint into the $store_kind store"
  run ctl machine exec m1 'echo one > /workspace/version'
  expect 0 "$code" "writing version one"
  one=$(fs_of fs_after "$err")
  [[ "$one" =~ ^[0-9a-f]{64}$ ]] || fail "invalid first fs_after in: $err"
  run ctl machine exec m1 'echo two > /workspace/version'
  expect 0 "$code" "writing version two"
  two=$(fs_of fs_after "$err")
  [[ "$two" =~ ^[0-9a-f]{64}$ ]] && [ "$two" != "$one" ] || fail "the second call's fs_after: $err"
  history_has_portable() {
    ctl machine history m1 | awk -v want="$1" '$1 == want && $2 == "portable" { found=1 } END { exit !found }'
  }
  wait_for 60 "$one portable" history_has_portable "$one"
  wait_for 60 "$two portable" history_has_portable "$two"
  keys=$(store_keys o/)
  grep -qE "^o/[^/]+/snap/$one\$" <<<"$keys" || fail "no snapshot object for $one in the store"
  grep -qE "^o/[^/]+/snap/$two\$" <<<"$keys" || fail "no snapshot object for $two in the store"
  grep -qE '^o/[^/]+/packs/[0-9a-f]{64}$' <<<"$keys" || fail "no packs in the store"
  step "smoke: a restore brings the earlier snapshot's files back"
  ctl machine restore m1 "$one"
  restored_version_one() {
    ctl machine exec m1 --no-commit 'cat /workspace/version' 2>/dev/null | grep -qx one
  }
  wait_for 180 "m1 remounted at $one" restored_version_one
  step "smoke: ok"
  exit 0
fi

step "bash: output, streams and exit codes"
run ctl machine exec m1 'echo out; echo err >&2; exit 3'
expect 3 "$code" "exit code"
expect out "$out" "stdout"
contains err "$err" "stderr"
run ctl machine exec m1 'true'
expect 0 "$code" "true"
run ctl machine exec m1 'false'
expect 1 "$code" "false"
run ctl machine exec m1 'no-such-command'
expect 127 "$code" "a missing command"
contains "not found" "$err" "a missing command's stderr"

step "bash: it's a microVM, with the machine's environment"
run ctl machine exec m1 'uname -m; nproc; echo "$GREETING"'
expect 0 "$code" "uname"
expect "$(printf '%s\n%s\n%s' "$(on uname -m)" 1 hello-e2e)" "$out" "arch, CPUs, env"
run ctl machine exec m1 'cat /proc/sys/kernel/hostname'
contains m1 "$out" "hostname"

step "bash: a retry with the same idempotency key doesn't run it again"
run ctl machine exec m1 --idempotency-key once 'echo x >> /root/runs; wc -l < /root/runs'
expect 0 "$code" "first run"
expect 1 "$out" "first run's count"
run ctl machine exec m1 --idempotency-key once 'echo x >> /root/runs; wc -l < /root/runs'
expect 1 "$out" "the replayed result"
contains "recorded result" "$err" "the replay notice"
run ctl machine exec m1 'wc -l < /root/runs'
expect 1 "$out" "runs after the retry"

step "terminal: a login shell over the WebSocket, from the laptop"
# (Not the machine's env yet: the guest protocol's Terminal has none, §2.3.)
run sh -c "printf 'echo term-\$((6*7))\nexit\n' | docker exec -i $c anastroctl --anastroconfig $laptop machine shell m1"
expect 0 "$code" "terminal"
contains "term-42" "$out" "terminal output"
contains "root@m1" "$out" "the terminal's prompt"

step "signal: SIGINT stops a running command"
on sh -c "anastroctl --anastroconfig $client machine exec m1 'sleep 120' > /tmp/sleep.out 2>&1; echo \$? > /tmp/sleep.code" &
waiter=$!
wait_for 30 "sleep running" sh -c "docker exec $c anastroctl --anastroconfig $client machine exec m1 'pgrep -x sleep'"
ctl machine signal m1 2
wait "$waiter"
expect 130 "$(on cat /tmp/sleep.code)" "the interrupted call's exit code"
contains "signal 2" "$(on cat /tmp/sleep.out)" "the interrupted call's report"

step "network: out through NAT, but not to the node's private network (§2.3)"
run ctl machine exec m1 'timeout 5 bash -c "</dev/tcp/172.31.213.10/7443"'
[ "$code" -ne 0 ] || fail "the machine reached apid on the node's private address"
run ctl machine exec m1 'timeout 5 bash -c "</dev/tcp/10.213.0.1/7443"'
[ "$code" -ne 0 ] || fail "the machine reached the host on its bridge"
if [ "${ANASTRO_E2E_OFFLINE:-0}" != 1 ]; then
  run ctl machine exec m1 'timeout 10 bash -c "</dev/tcp/1.1.1.1/53"'
  expect 0 "$code" "egress to 1.1.1.1:53 (ANASTRO_E2E_OFFLINE=1 skips it)"
fi

step "network: nor to the LAN the node is on, whatever its addresses, once the host has a route to it (§2.3)"
# A LAN on public-looking addresses (TEST-NET-2), with a device on it: a veth
# into a network namespace. Nothing listens on port 9, so the device refuses
# at once whoever reaches it; a connection the firewall drops times out.
on sh -c 'ip netns add lan && ip link add anlan0 type veth peer name lan0 netns lan &&
  ip addr add 198.51.100.1/24 dev anlan0 && ip link set anlan0 up &&
  ip -n lan addr add 198.51.100.2/24 dev lan0 && ip -n lan link set lan0 up'
run on timeout 5 bash -c '</dev/tcp/198.51.100.2/9'
expect 1 "$code" "the node to the LAN's device (refused: it's there)"
wait_for 30 "the machines' firewall to take the new route" sh -c "docker exec $c nft list table inet anastro-machines | grep -q '198.51.100.0/24'"
run ctl machine exec m1 'timeout 5 bash -c "</dev/tcp/198.51.100.2/9"'
expect 124 "$code" "a machine to the LAN's device (dropped, not refused)"
on ip netns del lan

step "a restarted host agent adopts the running VM"
unit=$(vm_units)
pid=$(on systemctl show -p MainPID --value "$unit")
on systemctl restart anastro-hostagent.service
wait_for 60 "the host agent" active anastro-hostagent.service
wait_for 60 "bash after the restart" ctl machine exec m1 true
expect "$pid" "$(on systemctl show -p MainPID --value "$unit")" "Cloud Hypervisor's PID"
expect running "$(machine_state m1)" "m1 after the restart"

step "a restarted dwfsd seals the workspace first, and the machine comes back on a new mount"
run ctl machine exec m1 --no-commit 'echo sealed > /workspace/at-restart'
expect 0 "$code" "writing before the restart"
started=$(date +%s)
on systemctl restart anastro-dwfsd.service
took=$(($(date +%s) - started))
[ "$took" -lt 30 ] || fail "dwfsd took ${took}s to restart"
wait_for 180 "m1 on a new mount" sh -c "docker exec $c anastroctl --anastroconfig $client machine exec m1 --no-commit 'cat /workspace/at-restart' 2>/dev/null | grep -qx sealed"
contains fuse "$(fstype "/var/lib/anastro-vms/workspaces/$m1")" "m1's workspace after the restart"

step "a rollout reboots the only node: its machine is saved and restored where it was, its processes, own disk and workspace with it (§9.6)"
# The operator's copy of the repo from here on, with a change only a reboot
# takes: DNS for node1's interface.
repo=/var/lib/operator/repo
on sh -c "rm -rf $repo && cp -R /anastro-e2e/repo $repo"
on sed -i 's|^gateway   = "172.31.213.1"$|&\ndns       = ["172.31.213.1"]|' "$repo/nodes/node1.toml"
on grep -q '^dns ' "$repo/nodes/node1.toml" || fail "couldn't add DNS to node1's config"
# A command that runs on (a process it left behind would die with it), until
# it's killed.
on sh -c "anastroctl --anastroconfig $client machine exec m1 --no-commit 'echo own-disk > /root/disk-reboot; echo \$\$ > /root/counter.pid; exec 3>>/workspace/reboot-log; i=0; while :; do i=\$((i+1)); echo \$i > /root/counter; echo \$i >&3; sleep 0.2; done' >/dev/null 2>&1" &
wait_for 20 "the counter" ctl machine exec m1 --no-commit 'test -s /root/counter'
run ctl machine exec m1 --no-commit 'cat /proc/sys/kernel/random/boot_id; cat /root/counter'
guest_boot=$(sed -n 1p <<<"$out") count0=$(sed -n 2p <<<"$out")
node1_boot=$(on cat /proc/sys/kernel/random/boot_id)
# The operator works from node2, not in the cluster yet: node1 takes what
# runs on it down with it.
on tar -C /var/lib/operator -cf - repo | on2 sh -c 'mkdir -p /var/lib/operator && tar -C /var/lib/operator -xf -'
only=/var/lib/operator/only/client.toml
on2 sh -c "mkdir -p /var/lib/operator/only && printf 'current = \"e2e\"\n[contexts.e2e]\nnodes = [{ name = \"node1\", node_id = \"$node_id\", addrs = [\"172.31.213.10:7444\"] }]\n' > $only"
on2 install -m 600 /anastro-e2e/operator.key /var/lib/operator/operator.key
run on2 anastroctl --anastroconfig "$only" --operator-key /var/lib/operator/operator.key -C "$repo" cluster apply -n node1 --reboot
echo "$out"
expect 0 "$code" "apply -n node1 --reboot: $err"
for line in "saved across the reboot" "back up"; do
  contains "$line" "$out" "the rollout's report"
done
[ "$(on cat /proc/sys/kernel/random/boot_id)" != "$node1_boot" ] || fail "node1 didn't reboot"
wait_for 180 "m1 running" sh -c "docker exec $c anastroctl --anastroconfig $client machine get m1 | grep -q '^state  *running'"
run ctl machine exec m1 --no-commit 'cat /proc/sys/kernel/random/boot_id; kill -0 "$(cat /root/counter.pid)" && echo alive; cat /root/counter; cat /root/disk-reboot; tail -n1 /workspace/reboot-log'
expect 0 "$code" "probing m1 after the reboot: $err"
expect "$guest_boot" "$(sed -n 1p <<<"$out")" "m1's boot ID after the reboot (restored, not booted)"
expect alive "$(sed -n 2p <<<"$out")" "the counter's process after the reboot"
count=$(sed -n 3p <<<"$out")
[ "$count" -gt "$count0" ] || fail "the counter didn't go on: $count0, then $count"
expect own-disk "$(sed -n 4p <<<"$out")" "m1's own disk after the reboot"
[ "$(sed -n 5p <<<"$out")" -ge "$count" ] || fail "its open file on the workspace stopped at $(sed -n 5p <<<"$out")"
sleep 1
run ctl machine exec m1 --no-commit 'cat /root/counter; kill "$(cat /root/counter.pid)"'
[ "$(sed -n 1p <<<"$out")" -gt "$count" ] || fail "the counter stopped after the restore"
contains fuse "$(fstype "/var/lib/anastro-vms/workspaces/$m1")" "m1's workspace after the reboot"
on test ! -e "/var/lib/anastro-vms/machines/$m1/saved" || fail "m1's saved VM is still there"

step "spin-down: the VM goes, the disk stays, the workspace is checkpointed and unmounted"
# No commit: spin-down's own checkpoint must take what the guest wrote.
run ctl machine exec m1 --no-commit 'echo kept > /root/marker && mkdir -p /workspace/src && echo ws-kept > /workspace/src/marker'
expect 0 "$code" "writing the markers"
ctl machine spin-down m1
wait_for 120 "m1 stopped" sh -c "[ \"\$(docker exec $c anastroctl --anastroconfig $client machine get m1 | awk '\$1 == \"state\" { print \$2 }')\" = stopped ]"
expect 0 "$(vm_units | wc -l | tr -d ' ')" "Cloud Hypervisor units once stopped"
wait_for 60 "m1's workspace unmounted" sh -c "! docker exec $c findmnt --mountpoint /var/lib/anastro-vms/workspaces/$m1"
[ "$(machine_field m1 head)" != - ] || fail "m1 has no head after spin-down"

step "resume: it boots again with its disk and its workspace"
ctl machine resume m1
wait_for 180 "m1 running" sh -c "docker exec $c anastroctl --anastroconfig $client machine get m1 | grep -q '^state  *running'"
run ctl machine exec m1 'cat /root/marker /workspace/src/marker'
expect "$(printf 'kept\nws-kept')" "$out" "the markers after resume"

step "bash resumes a stopped machine itself (§15.4)"
ctl machine spin-down m1
wait_for 120 "m1 stopped" sh -c "[ \"\$(docker exec $c anastroctl --anastroconfig $client machine get m1 | awk '\$1 == \"state\" { print \$2 }')\" = stopped ]"
run ctl machine exec m1 'cat /root/marker'
expect 0 "$code" "bash on a stopped machine"
expect kept "$out" "the marker"
expect running "$(machine_state m1)" "m1 after bash"

step "hosts list counts the machine"
hosts=$(ctl cluster host list)
echo "$hosts"
expect 1 "$(awk '$1 == "node1" { print $3 }' <<<"$hosts")" "node1's machines"

step "a committing bash checkpoints: fs_before and fs_after (§14.5)"
run ctl machine exec m1 'echo one > /workspace/version'
expect 0 "$code" "writing version one"
one=$(fs_of fs_after "$err")
[ -n "$one" ] || fail "no fs_after in: $err"
[ -n "$(fs_of fs_before "$err")" ] || fail "no fs_before in: $err"
run ctl machine exec m1 'echo two > /workspace/version'
expect "$one" "$(fs_of fs_before "$err")" "the second call's fs_before"
two=$(fs_of fs_after "$err")
[ -n "$two" ] && [ "$two" != "$one" ] || fail "the second call's fs_after: $err"
expect "$two" "$(machine_field m1 head)" "m1's head"
run ctl machine exec m1 --no-commit 'true'
[ -z "$(fs_of fs_after "$err")" ] || fail "a call without commit checkpointed: $err"

step "dwfsd uploaded them to the $store_kind workspaces store, where schedd's GC may delete them (§13.12)"
wait_for 60 "$two portable" sh -c "docker exec $c anastroctl --anastroconfig $client machine history m1 | grep -q '^$two  *portable'"
grep -qE "^o/[^/]+/snap/$two\$" <<<"$(store_keys o/)" || fail "no snapshot object for $two in the store"
grep -qE '^o/[^/]+/packs/[0-9a-f]{64}$' <<<"$(store_keys o/)" || fail "no packs in the store"
case "$store_kind" in
local)
  for d in $(on find "$local_store" -type d); do
    on runuser -u anastro -- test -w "$d" || fail "$d isn't writable by schedd's user: $(on ls -ld "$d")"
  done
  ;;
s3 | garage) on test ! -e "$local_store/o" || fail "objects in $local_store with an $store_kind store" ;;
esac

step "machine history lists the snapshots, newest first"
history=$(ctl machine history m1)
echo "$history"
expect "$two" "$(awk 'NR == 2 { print $1 }' <<<"$history")" "the newest snapshot"
expect "*" "$(awk -v s="$two" '$1 == s { print $NF }' <<<"$history")" "the head's mark"
contains "$one" "$history" "history"
[ "$(awk 'NR > 1' <<<"$history" | wc -l)" -ge 3 ] || fail "fewer than three snapshots"

step "restore: an earlier snapshot's files come back, on a new branch"
branch=$(machine_field m1 branch)
ctl machine restore m1 "$one"
wait_for 180 "m1 remounted at $one" sh -c "docker exec $c anastroctl --anastroconfig $client machine exec m1 --no-commit 'cat /workspace/version' 2>/dev/null | grep -qx one"
[ "$(machine_field m1 branch)" != "$branch" ] || fail "m1's branch didn't change"
run ctl machine exec m1 'cat /workspace/version /workspace/src/marker'
expect "$(printf 'one\nws-kept')" "$out" "the restored workspace"
contains "$two" "$(ctl machine history m1)" "history after the restore (the old branch's snapshots)"

step "a machine made --from a snapshot sees its files, in a workspace of its own"
ctl --org e2e machine create --project "$project" --name m2 --cpus 1 --memory 512MiB --disk 2GiB --from "$two"
wait_for 180 "m2 running" sh -c "docker exec $c anastroctl --anastroconfig $client machine get m2 | grep -q '^state  *running'"
ws2=$(machine_field m2 workspace)
[ -n "$ws2" ] && [ "$ws2" != "$ws1" ] || fail "m2's workspace: $ws2"
run ctl machine exec m2 'cat /workspace/version /workspace/src/marker; echo m2 > /workspace/version'
expect "$(printf 'two\nws-kept')" "$out" "m2's workspace"
run ctl machine exec m1 'cat /workspace/version'
expect one "$out" "m1's workspace after m2 wrote"

# Diffs and reads of snapshots, .dwfs.toml's layers, hooks and services.
# shellcheck source=nix/kvm-e2e/test-fs.sh
. "$(dirname "$0")/test-fs.sh"

step "destroy: the machines, their VMs, disks, mounts and leases go"
m2=$(machine_field m2 id)
ctl machine delete m1
ctl machine delete m2
for m in m1 m2; do
  wait_for 120 "$m gone" sh -c "docker exec $c anastroctl --anastroconfig $client machine get $m 2>&1 | grep -q 'no machine named'"
done
wait_for 60 "no Cloud Hypervisor units" sh -c "[ -z \"\$(docker exec $c systemctl list-units --plain --no-legend 'anastro-vm-*')\" ]"
for id in "$m1" "$m2"; do
  wait_for 60 "$id's disk gone" sh -c "! docker exec $c test -e /var/lib/anastro-vms/machines/$id"
  wait_for 60 "$id's workspace unmounted" sh -c "! docker exec $c findmnt --mountpoint /var/lib/anastro-vms/workspaces/$id"
done
expect "[]" "$(on curl -sf --unix-socket /run/anastro-dwfsd/dwfsd.sock http://dwfsd/v1/mounts)" "dwfsd's mounts"
for ws in "$ws1" "$ws2"; do
  wait_for 120 "$ws's leases released" sh -c "[ \"\$(docker exec $c runuser -u postgres -- psql -d anastro -tAc \"select count(*) from dwfs.leases where workspace_id = '$ws' and released_at is null\")\" = 0 ]"
done
run ctl machine exec "$m1" 'true'
[ "$code" -ne 0 ] || fail "bash ran on a destroyed machine"
expect 0 "$(ctl cluster host list | awk '$1 == "node1" { print $3 }')" "node1's machines after destroy"

# Before node2 joins: GC's checks want node1's runner, and only it, and the
# threads' machines land on node1, beside apid and the sidecar they restart.
. "$(dirname "$0")/test-gc.sh"
"$(dirname "$0")/test-threads.sh" "$c" "$project"
"$(dirname "$0")/test-assistant.sh" "$c" "$project"

step "the worker-only node2 runs only the host agent and dwfsd (§2.3)"
for unit in anastro-hostagent anastro-dwfsd; do
  wait_for 120 "$unit on node2" on2 systemctl is-active --quiet "$unit.service"
done
for unit in postgresql anastro-apid anastro-schedd anastro-keyd anastro-relay; do
  ! on2 systemctl is-active --quiet "$unit.service" || fail "$unit runs on node2"
done
# Its seed names no endpoints, so its host agent has no control plane to
# register with yet.
[ -z "$(host_field node2 1)" ] || fail "node2 registered before it was told where"

step "node2 joins: configs pinned to both nodes' endpoints name the control plane, and node2 to it (§2.3, §4.4)"
node2_id=$(on2 cat /var/lib/anastro-node/iroh.id)
both=/var/lib/operator/both/client.toml
on mkdir -p /var/lib/operator/both
on sh -c "printf 'current = \"e2e\"\n[contexts.e2e]\nnodes = [{ name = \"node1\", node_id = \"$node_id\", addrs = [\"127.0.0.1:7444\"] }, { name = \"node2\", node_id = \"$node2_id\", addrs = [\"172.31.213.11:7444\"] }]\n' > $both"
run on anastroctl --anastroconfig "$both" --operator-key /var/lib/operator/operator.key -C "$repo" cluster apply
echo "$out"
expect 0 "$code" "apply to both nodes: $err"
contains "node2" "$out" "apply's report"
wait_for 120 "node2 ready" sh -c "docker exec $c anastroctl --anastroconfig $client cluster host list | grep -E '^node2 +ready'"
hosts=$(ctl cluster host list)
echo "$hosts"
expect "-" "$(awk '$1 == "node2" { print $NF }' <<<"$hosts")" "node2's taints"
expect "controlplane:trusted-only" "$(awk '$1 == "node1" { print $NF }' <<<"$hosts")" "node1's taints, now that the cluster has a worker"
host2=$(on2 cat /var/lib/anastro-hostagent/iroh.id)
expect "$host2" "$(sql "select endpoint_id from machines.hosts where node = 'node2'")" "node2's host endpoint"

step "a machine lands on node2, the only host it tolerates, and runs bash there"
ctl --org e2e machine create --project "$project" --name m3 --cpus 1 --memory 512MiB --disk 2GiB --env GREETING=hello-node2
wait_for 180 "m3 running" sh -c "docker exec $c anastroctl --anastroconfig $client machine get m3 | grep -q '^state  *running'"
expect node2 "$(machine_field m3 host)" "m3's host"
expect 1 "$(vm_units2 | wc -l | tr -d ' ')" "Cloud Hypervisor units on node2"
expect 0 "$(vm_units | wc -l | tr -d ' ')" "Cloud Hypervisor units on node1"
run ctl machine exec m3 'echo "$GREETING"; cat /proc/sys/kernel/hostname'
expect 0 "$code" "bash on node2"
expect "$(printf 'hello-node2\nm3')" "$out" "m3's env and hostname"

step "its workspace: node2's dwfsd mounts it, under a lease granted to node2's host agent (§13.10)"
m3=$(machine_field m3 id)
ws3=$(machine_field m3 workspace)
contains fuse "$(fstype2 "/var/lib/anastro-vms/workspaces/$m3")" "m3's workspace on node2"
[ -z "$(fstype "/var/lib/anastro-vms/workspaces/$m3")" ] || fail "m3's workspace is mounted on node1"
expect "$host2" "$(sql "select runner from dwfs.grants where workspace_id = '$ws3' and mode = 'rw' and revoked_at is null")" "the workspace's grant"
expect "$host2" "$(sql "select runner from dwfs.leases where workspace_id = '$ws3' and released_at is null")" "the workspace's lease"
run ctl machine exec m3 'awk '\''$2 == "/workspace" { print $3 }'\'' /proc/mounts'
expect virtiofs "$out" "/workspace in m3"

step "a committing call on node2 checkpoints, and the snapshot becomes Portable in the $store_kind store"
run ctl machine exec m3 'mkdir -p /workspace/src && echo from-node2 > /workspace/src/where'
expect 0 "$code" "writing on node2"
three=$(fs_of fs_after "$err")
[ -n "$three" ] || fail "no fs_after in: $err"
expect "$three" "$(machine_field m3 head)" "m3's head"
wait_for 60 "$three portable" sh -c "docker exec $c anastroctl --anastroconfig $client machine history m3 | grep -q '^$three  *portable'"
run ctl machine checkpoint m3
expect 0 "$code" "machine checkpoint on node2: $err"

step "a move waits, the machine running where it is, while no other host it tolerates has room (§13.7)"
run ctl machine move m3 node1 --timeout 15
expect 1 "$code" "moving m3 to a host it doesn't tolerate"
contains "taint" "$err$out" "why it can't go"
expect running "$(machine_state m3)" "m3 while its move waits"
expect node2 "$(machine_field m3 host)" "m3's host while its move waits"
ctl machine delete m3
wait_for 120 "m3 gone" sh -c "docker exec $c anastroctl --anastroconfig $client machine get m3 2>&1 | grep -q 'no machine named'"

step "graceful move: m4 checkpoints on node2, hands its workspace over, and boots on node1 with what it wrote (§13.7)"
ctl --org e2e machine create --project "$project" --name m4 --cpus 1 --memory 512MiB --disk 2GiB --toleration controlplane:trusted-only
wait_for 180 "m4 running" sh -c "docker exec $c anastroctl --anastroconfig $client machine get m4 | grep -q '^state  *running'"
expect node2 "$(machine_field m4 host)" "m4's host: dedicated workers first"
m4=$(machine_field m4 id)
ws4=$(machine_field m4 workspace)
run ctl machine exec m4 'mkdir -p /workspace/src && echo committed-on-node2 > /workspace/src/a'
expect 0 "$code" "a committed write on node2"
run ctl machine exec m4 --no-commit 'echo uncommitted-on-node2 > /workspace/src/b && echo on-the-disk > /root/disk'
expect 0 "$code" "an uncommitted write on node2"
# What would notice a reboot, from m4's next boot on (§13.5): a counter that
# counts into a file on the machine's own disk and appends to a file it holds
# open on the workspace, five times a second, and a process holding a file in
# the local layer (node_modules/ by default, never in a snapshot) open.
toml=$(base64 <<'EOF' | tr -d '\n'
format = 1

[[service]]
name = "counter"
run  = 'echo $$ > /root/counter.pid; exec 3>>/workspace/src/log; i=0; while :; do i=$((i+1)); echo $i > /root/counter; echo $i >&3; sleep 0.2; done'

[[service]]
name = "holder"
run  = 'mkdir -p /workspace/node_modules && echo local-layer > /workspace/node_modules/dep.js && exec 4</workspace/node_modules/dep.js && echo $$ > /root/holder.pid && exec sleep infinity'
EOF
)
run ctl machine exec m4 "echo $toml | base64 -d > /workspace/.dwfs.toml"
expect 0 "$code" "writing m4's .dwfs.toml: $err"
epoch=$(sql "select max(epoch) from dwfs.leases where workspace_id = '$ws4'")
run ctl machine move m4 node1 --graceful
echo "$out"
expect 0 "$code" "machine move m4 node1 --graceful: $err"
contains "running on node1" "$out" "machine move's report"
expect node1 "$(machine_field m4 host)" "m4's host after the move"
run ctl machine exec m4 'cat /workspace/src/a /workspace/src/b; cat /proc/sys/kernel/hostname'
expect 0 "$code" "bash on node1 after the move"
expect "$(printf 'committed-on-node2\nuncommitted-on-node2\nm4')" "$out" "m4's workspace after the move"
contains fuse "$(fstype "/var/lib/anastro-vms/workspaces/$m4")" "m4's workspace on node1"
host1=$(on cat /var/lib/anastro-hostagent/iroh.id)
expect "$host1" "$(sql "select runner from dwfs.leases where workspace_id = '$ws4' and released_at is null")" "the lease, node1's now"
[ "$(sql "select max(epoch) from dwfs.leases where workspace_id = '$ws4'")" -gt "$epoch" ] || fail "the lease's epoch didn't move on"
expect "$host1" "$(sql "select runner from dwfs.grants where workspace_id = '$ws4' and mode = 'rw' and revoked_at is null")" "the grant, node1's now"
# Its own disk stayed behind with node2, which drops it.
run ctl machine exec m4 'cat /root/disk'
[ "$code" -ne 0 ] || fail "m4's disk came along: $out"
wait_for 60 "node2 dropping m4" sh -c "! docker exec $c2 test -e /var/lib/anastro-vms/machines/$m4"
expect 0 "$(vm_units2 | wc -l | tr -d ' ')" "Cloud Hypervisor units on node2 after the move"
[ -z "$(fstype2 "/var/lib/anastro-vms/workspaces/$m4")" ] || fail "m4's workspace is still mounted on node2"
expect 1 "$(vm_units | wc -l | tr -d ' ')" "Cloud Hypervisor units on node1 after the move"

# m4's [[service]]s, started at its boot on node1, run on through it.
step "live move: m4 runs on from node1 to node2, its processes, open files, own disk and address with it (§9.6)"
run ctl machine exec m4 --no-commit 'echo own-disk > /root/disk-live'
expect 0 "$code" "writing m4's own disk: $err"
wait_for 60 "the counter" ctl machine exec m4 --no-commit 'test -s /root/counter && test -s /root/counter.pid'
wait_for 60 "the local layer's holder" ctl machine exec m4 --no-commit 'test -s /root/holder.pid && test -e /proc/$(cat /root/holder.pid)/fd/4'
# `probe <machine>`: its boot ID, whether the counter's process lives, its
# count, what it last appended on the workspace, and its uptime.
probe() {
  run ctl machine exec "$1" --no-commit 'cat /proc/sys/kernel/random/boot_id; kill -0 "$(cat /root/counter.pid)" && echo alive; cat /root/counter; tail -n1 /workspace/src/log; cut -d" " -f1 /proc/uptime'
  expect 0 "$code" "probing $1: $err"
  boot=$(sed -n 1p <<<"$out") alive=$(sed -n 2p <<<"$out") count=$(sed -n 3p <<<"$out")
  appended=$(sed -n 4p <<<"$out") uptime=$(sed -n 5p <<<"$out")
  # The count, then the line: the loop may have gone round once between.
  [ "$appended" -ge "$count" ] && [ "$appended" -le $((count + 1)) ] ||
    fail "$1's counter wrote $count, but its open file on the workspace has $appended"
}
probe m4
boot0=$boot count0=$count uptime0=$uptime
expect alive "$alive" "the counter before the live move"
addr=$(machine_field m4 ip)
mac=$(ctl machine exec m4 --no-commit 'cat /sys/class/net/eth0/address')
epoch=$(sql "select max(epoch) from dwfs.leases where workspace_id = '$ws4'")
# `live_move <machine> <node>`: move it live, and check the pause.
max_pause=1000
live_move() {
  run ctl machine move "$1" "$2"
  echo "$out"
  expect 0 "$code" "machine move $1 $2 (live): $err"
  contains "running on $2 (live, paused" "$out" "the live move's report"
  pause=$(sed -n 's/.*(live, paused \([0-9]*\) ms.*/\1/p' <<<"$out")
  echo "kvm-e2e: $1 paused ${pause} ms moving to $2" >&2
  [ -n "$pause" ] && [ "$pause" -le "$max_pause" ] ||
    fail "$1 was paused ${pause:-?} ms moving to $2, more than max_pause (${max_pause} ms)"
}
# A bash call streaming through the move: the guest agent keeps its command,
# and apid takes its output up again from node2, none lost or sent twice,
# the command run once.
on sh -c "anastroctl --anastroconfig $client machine exec m4 --no-commit 'echo ran >> /root/moving-runs; for i in \$(seq 1 150); do echo line\$i; sleep 0.2; done' >/tmp/moving.out 2>/tmp/moving.err; echo \$? >/tmp/moving.code" &
moving=$!
wait_for 30 "the streaming call's output" on grep -qx line3 /tmp/moving.out
live_move m4 node2
on grep -qx line150 /tmp/moving.out && fail "the streaming call ended before the move did: nothing to resume"
wait "$moving"
expect 0 "$(on cat /tmp/moving.code)" "the call streaming through the live move ($(on cat /tmp/moving.err))"
expect "$(seq 1 150 | sed 's/^/line/')" "$(on cat /tmp/moving.out)" "its output, from both hosts"
expect node2 "$(sql "select h.node from machines.bash_runs r join machines.hosts h on h.id = r.host_id where r.command like 'echo ran >> /root/moving-runs%'")" "where it ended"
expect ran "$(ctl machine exec m4 --no-commit 'cat /root/moving-runs')" "how many times it ran"
expect node2 "$(machine_field m4 host)" "m4's host after the live move"
expect "$addr" "$(machine_field m4 ip)" "m4's address after the live move"
expect true "$(sql "select last_move->>'live' from machines.machines where id = '$m4'")" "m4's last move"
probe m4
expect "$boot0" "$boot" "m4's boot ID after the live move (no reboot)"
expect alive "$alive" "the counter's process after the live move"
[ "$count" -gt "$count0" ] || fail "the counter didn't go on: $count0, then $count"
awk -v a="$uptime" -v b="$uptime0" 'BEGIN { exit !(a > b) }' || fail "m4's uptime went back: $uptime0, then $uptime"
count1=$count
sleep 1
probe m4
[ "$count" -gt "$count1" ] || fail "the counter stopped after the live move: $count1, then $count"
expect "$mac" "$(ctl machine exec m4 --no-commit 'cat /sys/class/net/eth0/address')" "m4's MAC after the live move"
run ctl machine exec m4 --no-commit 'cat /root/disk-live /workspace/src/a /workspace/src/b'
expect "$(printf 'own-disk\ncommitted-on-node2\nuncommitted-on-node2')" "$out" "m4's own disk and workspace after the live move"
run ctl machine exec m4 --no-commit 'cat /workspace/node_modules/dep.js /proc/$(cat /root/holder.pid)/fd/4'
expect "$(printf 'local-layer\nlocal-layer')" "$out" "m4's local layer, and a file held open in it, after the live move: $err"
if [ "${ANASTRO_E2E_OFFLINE:-0}" != 1 ]; then
  run ctl machine exec m4 --no-commit 'timeout 10 bash -c "</dev/tcp/1.1.1.1/53"'
  expect 0 "$code" "egress from node2 after the live move"
fi
contains fuse "$(fstype2 "/var/lib/anastro-vms/workspaces/$m4")" "m4's workspace on node2"
expect "$host2" "$(sql "select runner from dwfs.leases where workspace_id = '$ws4' and released_at is null")" "the lease, node2's now"
[ "$(sql "select max(epoch) from dwfs.leases where workspace_id = '$ws4'")" -gt "$epoch" ] || fail "the lease's epoch didn't move on in the live move"
expect "$host2" "$(sql "select runner from dwfs.grants where workspace_id = '$ws4' and mode = 'rw' and revoked_at is null")" "the grant, node2's now"
wait_for 60 "node1 dropping m4" sh -c "! docker exec $c test -e /var/lib/anastro-vms/machines/$m4"
expect 0 "$(vm_units | wc -l | tr -d ' ')" "Cloud Hypervisor units on node1 after the live move"
expect 1 "$(vm_units2 | wc -l | tr -d ' ')" "Cloud Hypervisor units on node2 after the live move"
[ -z "$(fstype "/var/lib/anastro-vms/workspaces/$m4")" ] || fail "m4's workspace is still mounted on node1"

step "live move back: m4 runs on from node2 to node1, a terminal open through it"
# The terminal's keystrokes come through a FIFO, held open meanwhile. The
# guest keeps its shell, and apid attaches to it again on node1: its output
# none lost or sent twice, the same shell after.
on sh -c 'rm -f /tmp/term.*; mkfifo /tmp/term.in; sleep 600 </dev/null 1<>/tmp/term.in 2>/dev/null & echo $! >/tmp/term.hold'
on sh -c "anastroctl --anastroconfig $client machine shell m4 </tmp/term.in >/tmp/term.out 2>/tmp/term.err; echo \$? >/tmp/term.code" &
term=$!
keys() { printf '%s\n' "$1" | on sh -c 'cat >/tmp/term.in'; }
# Its output's lines, without the shell's escapes (bracketed paste) or the
# guest's own OSC naming the program that runs (`ESC ] 6973 ; name BEL`).
term_lines() { on sed -e 's/\x1b\][^\x07]*\x07//g; s/\x1b\[[0-9;?]*[a-zA-Z]//g; s/\r//g' /tmp/term.out | grep -x "$1" || true; }
term_has() { [ -n "$(term_lines "$1")" ]; }
keys 'echo shell-$$'
wait_for 30 "the terminal's shell" term_has 'shell-[0-9]*'
shell=$(term_lines 'shell-[0-9]*')
keys 'for i in $(seq 1 100); do echo tick$i; sleep 0.2; done'
wait_for 30 "the terminal's output" term_has tick3
live_move m4 node1
term_has tick100 && fail "the terminal's loop ended before the move did: nothing to resume"
wait_for 60 "the terminal's loop" term_has tick100
keys 'echo after-$((6*7)) shell-$$'
keys exit
wait_for 30 "the terminal to close" on test -s /tmp/term.code
wait "$term"
on sh -c 'kill "$(cat /tmp/term.hold)"'
expect 0 "$(on cat /tmp/term.code)" "the terminal open through the live move ($(on cat /tmp/term.err))"
expect "$(seq 1 100 | sed 's/^/tick/')" "$(term_lines 'tick[0-9]*')" "its output, from both hosts"
expect "after-42 $shell" "$(term_lines 'after-42 .*')" "the shell after the move"
probe m4
expect "$boot0" "$boot" "m4's boot ID after the second live move"
expect alive "$alive" "the counter's process after the second live move"
wait_for 60 "node2 dropping m4" sh -c "! docker exec $c2 test -e /var/lib/anastro-vms/machines/$m4"

step "drain: node1's machines live-move to node2, and it takes none until it's uncordoned (§9.6)"
run ctl machine exec m4 --no-commit 'echo before-drain > /workspace/src/c'
expect 0 "$code" "writing before the drain"
run ctl cluster host drain node1
echo "$out"
expect 0 "$code" "hosts drain node1: $err"
contains "node1: drained" "$out" "the drain's report"
expect node2 "$(machine_field m4 host)" "m4's host after the drain"
wait_for 180 "m4 running on node2" sh -c "docker exec $c anastroctl --anastroconfig $client machine get m4 | grep -q '^state  *running'"
run ctl machine exec m4 'cat /workspace/src/a /workspace/src/b /workspace/src/c'
expect "$(printf 'committed-on-node2\nuncommitted-on-node2\nbefore-drain')" "$out" "m4's workspace after the drain"
expect true "$(sql "select last_move->>'live' from machines.machines where id = '$m4'")" "the drain's move"
echo "kvm-e2e: m4 paused $(sql "select last_move->>'pause_ms' from machines.machines where id = '$m4'") ms in the drain" >&2
probe m4
expect "$boot0" "$boot" "m4's boot ID after the drain (no reboot)"
expect alive "$alive" "the counter's process after the drain"
wait_for 60 "no Cloud Hypervisor units on node1" sh -c "[ -z \"\$(docker exec $c systemctl list-units --plain --no-legend 'anastro-vm-*')\" ]"
contains cordoned "$(host_field node1 2)" "node1 after the drain"
ctl --org e2e machine create --project "$project" --name m5 --cpus 1 --memory 512MiB --disk 2GiB --toleration controlplane:trusted-only
wait_for 180 "m5 running" sh -c "docker exec $c anastroctl --anastroconfig $client machine get m5 | grep -q '^state  *running'"
expect node2 "$(machine_field m5 host)" "a new machine's host while node1 is cordoned"
ctl cluster host uncordon node1
expect 2 "$(host_field node2 3)" "node2's machines"
expect 0 "$(host_field node1 3)" "node1's machines"

step "a rollout reboots node2 drained: its machines live-move to node1, it comes back and is uncordoned, and the rebalance takes them back to the worker (§9.6)"
# A change only a reboot takes: DNS for node2's interface.
on sed -i 's|^gateway   = "172.31.213.1"$|&\ndns       = ["172.31.213.1"]|' "$repo/nodes/node2.toml"
on grep -q '^dns ' "$repo/nodes/node2.toml" || fail "couldn't add DNS to node2's config"
node2_boot=$(on2 cat /proc/sys/kernel/random/boot_id)
run on anastroctl --anastroconfig "$both" --operator-key /var/lib/operator/operator.key -C "$repo" cluster apply -n node2 --reboot
echo "$out"
expect 0 "$code" "apply -n node2 --reboot: $err"
for line in "node2: draining" "node2: drained" "back up" "node2: uncordoned" "rebalance: done, 2 machines moved"; do
  contains "$line" "$out" "the rollout's report"
done
[ "$(on2 cat /proc/sys/kernel/random/boot_id)" != "$node2_boot" ] || fail "node2 didn't reboot"
expect ready "$(host_field node2 2)" "node2 after the rollout"
expect 0 "$(host_field node1 3)" "node1's machines after the rebalance"
expect 2 "$(host_field node2 3)" "node2's machines after the rebalance"
for m in m4 m5; do
  expect true "$(sql "select last_move->>'live' from machines.machines where name = '$m'")" "$m's last move"
done
probe m4
expect "$boot0" "$boot" "m4's boot ID after the rollout (no reboot)"
expect alive "$alive" "the counter's process after the rollout"
run ctl machine exec m4 'cat /workspace/src/a /workspace/src/b /workspace/src/c'
expect "$(printf 'committed-on-node2\nuncommitted-on-node2\nbefore-drain')" "$out" "m4's workspace after the rollout"

step "the machines are destroyed, their leases released"
for m in m4 m5; do
  ctl machine delete "$m"
  wait_for 120 "$m gone" sh -c "docker exec $c anastroctl --anastroconfig $client machine get $m 2>&1 | grep -q 'no machine named'"
done
wait_for 60 "no Cloud Hypervisor units on node1" sh -c "[ -z \"\$(docker exec $c systemctl list-units --plain --no-legend 'anastro-vm-*')\" ]"
wait_for 60 "no Cloud Hypervisor units on node2" sh -c "[ -z \"\$(docker exec $c2 systemctl list-units --plain --no-legend 'anastro-vm-*')\" ]"
wait_for 120 "$ws4's leases released" sh -c "[ \"\$(docker exec $c runuser -u postgres -- psql -d anastro -tAc \"select count(*) from dwfs.leases where workspace_id = '$ws4' and released_at is null\")\" = 0 ]"
expect "[]" "$(on2 curl -sf --unix-socket /run/anastro-dwfsd/dwfsd.sock http://dwfsd/v1/mounts)" "node2's dwfsd's mounts"

printf '\nkvm-e2e: all checks passed\n' >&2
