#!/usr/bin/env bash
# The KVM end-to-end lane's checks (§16.3), against the node e2e.sh booted:
# the operator, from inside the node, enrolls as the first admin, makes an
# org and a project, and takes a real machine through its life with
# anastroctl: create, bash (output, exit codes, env, failures, idempotency),
# terminal, signal, the disk across spin-down and resume, destroy, and the
# host listing. Each step says what it checks; the first that fails stops it.
#
#   test.sh <container>
set -euo pipefail

c=${1:?usage: test.sh <container>}
client=/var/lib/operator/client.toml

on() { docker exec -i "$c" "$@"; }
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
vm_units() { on systemctl list-units --plain --no-legend 'anastro-vm-*' | awk '{ print $1 }'; }

step "machined starts the converged node's services from its config"
for unit in postgresql anastro-apid anastro-schedd anastro-hostagent; do
  wait_for 180 "$unit" active "$unit.service"
done
wait_for 60 "apid's health" on sh -c "curl -sf http://127.0.0.1:7443/healthz | jq -e '.database == \"ok\"'"

step "the operator enrolls as the first admin (§18.3)"
node_id=$(on cat /var/lib/anastro-node/iroh.id)
on mkdir -p /var/lib/operator /var/lib/anastro-bootstrap
on sh -c "printf 'current = \"e2e\"\n[contexts.e2e]\nnodes = [{ name = \"node1\", node_id = \"$node_id\", addrs = [\"127.0.0.1:7444\"] }]\n' > $client"
device=$(ctl device id)
on sh -c "echo $device > /var/lib/anastro-bootstrap/admin"
wait_for 60 "cluster:admin" sh -c "docker exec $c anastroctl --anastroconfig $client whoami | grep -q cluster:admin"

step "a second device logs in, approved by the first (§18.3)"
laptop=/var/lib/operator/laptop/client.toml
on mkdir -p /var/lib/operator/laptop
on sh -c "sed 's|^\[contexts.e2e\]$|&\nhttps_api = \"http://127.0.0.1:7443\"|' $client > $laptop"
on sh -c "anastroctl --anastroconfig $laptop login --name laptop > /tmp/login.out 2>&1; echo \$? > /tmp/login.code" &
waiter=$!
wait_for 30 "a login code" on grep -q 'devices approve' /tmp/login.out
login_code=$(on awk '/devices approve/ { print $NF }' /tmp/login.out)
ctl devices approve "$login_code"
wait "$waiter"
expect 0 "$(on cat /tmp/login.code)" "anastroctl login"
contains "admin (cluster:admin)" "$(on anastroctl --anastroconfig "$laptop" whoami)" "the laptop's user"
contains laptop "$(ctl devices list)" "devices list"

step "the host agent registers its host, untainted on a one-node cluster (§2.3)"
wait_for 120 "node1 ready" sh -c "docker exec $c anastroctl --anastroconfig $client hosts list | grep -E '^node1 +ready'"
hosts=$(ctl hosts list)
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

step "bash: output, streams and exit codes"
run ctl bash m1 'echo out; echo err >&2; exit 3'
expect 3 "$code" "exit code"
expect out "$out" "stdout"
contains err "$err" "stderr"
run ctl bash m1 'true'
expect 0 "$code" "true"
run ctl bash m1 'false'
expect 1 "$code" "false"
run ctl bash m1 'no-such-command'
expect 127 "$code" "a missing command"
contains "not found" "$err" "a missing command's stderr"

step "bash: it's a microVM, with the machine's environment"
run ctl bash m1 'uname -m; nproc; echo "$GREETING"'
expect 0 "$code" "uname"
expect "$(printf '%s\n%s\n%s' "$(on uname -m)" 1 hello-e2e)" "$out" "arch, CPUs, env"
run ctl bash m1 'cat /proc/sys/kernel/hostname'
contains m1 "$out" "hostname"

step "bash: a retry with the same idempotency key doesn't run it again"
run ctl bash m1 --idempotency-key once 'echo x >> /root/runs; wc -l < /root/runs'
expect 0 "$code" "first run"
expect 1 "$out" "first run's count"
run ctl bash m1 --idempotency-key once 'echo x >> /root/runs; wc -l < /root/runs'
expect 1 "$out" "the replayed result"
contains "recorded result" "$err" "the replay notice"
run ctl bash m1 'wc -l < /root/runs'
expect 1 "$out" "runs after the retry"

step "terminal: a login shell over the WebSocket, from the laptop"
# (Not the machine's env yet: the guest protocol's Terminal has none, §2.3.)
run sh -c "printf 'echo term-\$((6*7))\nexit\n' | docker exec -i $c anastroctl --anastroconfig $laptop terminal m1"
expect 0 "$code" "terminal"
contains "term-42" "$out" "terminal output"
contains "root@m1" "$out" "the terminal's prompt"

step "signal: SIGINT stops a running command"
on sh -c "anastroctl --anastroconfig $client bash m1 'sleep 120' > /tmp/sleep.out 2>&1; echo \$? > /tmp/sleep.code" &
waiter=$!
wait_for 30 "sleep running" sh -c "docker exec $c anastroctl --anastroconfig $client bash m1 'pgrep -x sleep'"
ctl machine signal m1 2
wait "$waiter"
expect 130 "$(on cat /tmp/sleep.code)" "the interrupted call's exit code"
contains "signal 2" "$(on cat /tmp/sleep.out)" "the interrupted call's report"

step "network: out through NAT, but not to the node's private network (§2.3)"
run ctl bash m1 'timeout 5 bash -c "</dev/tcp/172.31.213.10/7443"'
[ "$code" -ne 0 ] || fail "the machine reached apid on the node's private address"
run ctl bash m1 'timeout 5 bash -c "</dev/tcp/10.213.0.1/7443"'
[ "$code" -ne 0 ] || fail "the machine reached the host on its bridge"
if [ "${ANASTRO_E2E_OFFLINE:-0}" != 1 ]; then
  run ctl bash m1 'timeout 10 bash -c "</dev/tcp/1.1.1.1/53"'
  expect 0 "$code" "egress to 1.1.1.1:53 (ANASTRO_E2E_OFFLINE=1 skips it)"
fi

step "a restarted host agent adopts the running VM"
unit=$(vm_units)
pid=$(on systemctl show -p MainPID --value "$unit")
on systemctl restart anastro-hostagent.service
wait_for 60 "the host agent" active anastro-hostagent.service
wait_for 60 "bash after the restart" ctl bash m1 true
expect "$pid" "$(on systemctl show -p MainPID --value "$unit")" "Cloud Hypervisor's PID"
expect running "$(machine_state m1)" "m1 after the restart"

step "spin-down: the VM goes, the disk stays"
run ctl bash m1 'echo kept > /root/marker'
expect 0 "$code" "writing the marker"
ctl machine spin-down m1
wait_for 120 "m1 stopped" sh -c "[ \"\$(docker exec $c anastroctl --anastroconfig $client machine get m1 | awk '\$1 == \"state\" { print \$2 }')\" = stopped ]"
expect 0 "$(vm_units | wc -l | tr -d ' ')" "Cloud Hypervisor units once stopped"

step "resume: it boots again with its disk"
ctl machine resume m1
wait_for 180 "m1 running" sh -c "docker exec $c anastroctl --anastroconfig $client machine get m1 | grep -q '^state  *running'"
run ctl bash m1 'cat /root/marker'
expect kept "$out" "the marker after resume"

step "bash resumes a stopped machine itself (§15.4)"
ctl machine spin-down m1
wait_for 120 "m1 stopped" sh -c "[ \"\$(docker exec $c anastroctl --anastroconfig $client machine get m1 | awk '\$1 == \"state\" { print \$2 }')\" = stopped ]"
run ctl bash m1 'cat /root/marker'
expect 0 "$code" "bash on a stopped machine"
expect kept "$out" "the marker"
expect running "$(machine_state m1)" "m1 after bash"

step "hosts list counts the machine"
hosts=$(ctl hosts list)
echo "$hosts"
expect 1 "$(awk '$1 == "node1" { print $3 }' <<<"$hosts")" "node1's machines"

step "destroy: the machine, its VM and its disk go"
id=$(ctl machine get m1 | awk '$1 == "id" { print $2 }')
ctl machine destroy m1
wait_for 120 "m1 gone" sh -c "docker exec $c anastroctl --anastroconfig $client machine get m1 2>&1 | grep -q 'no machine named'"
wait_for 60 "no Cloud Hypervisor units" sh -c "[ -z \"\$(docker exec $c systemctl list-units --plain --no-legend 'anastro-vm-*')\" ]"
wait_for 60 "m1's disk gone" sh -c "! docker exec $c test -e /var/lib/anastro-vms/machines/$id"
run ctl bash "$id" 'true'
[ "$code" -ne 0 ] || fail "bash ran on a destroyed machine"
expect 0 "$(ctl hosts list | awk '$1 == "node1" { print $3 }')" "node1's machines after destroy"

printf '\nkvm-e2e: all checks passed\n' >&2
