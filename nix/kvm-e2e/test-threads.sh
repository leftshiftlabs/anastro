#!/usr/bin/env bash
# The KVM end-to-end lane's thread checks (§14, §16.3), after test.sh's: a
# thread whose model is the lane's fake one (fake-model.ts, linked as the
# org's inference account) makes a real machine and runs bash in it, each
# committing call linked to its entry (§14.5), and a person's command in it an
# entry too; steering interrupts a running
# command or joins after it (§14.6); a rollback restores the machine's files
# and a fork gets a copy of the machine as it was (§14.7); restarting the
# sidecar or apid mid-command never runs it again (§14.10); agents in a
# machine reach the gateway with its machine token once the project lets
# them, and nothing else of apid's (§17.4). The model's
# script is each message: one tool call (`<tool> <json>`) or `say <text>` a
# line (fake-model.ts).
#
#   test-threads.sh <container> <project>
set -euo pipefail

c=${1:?usage: test-threads.sh <container> <project>}
project=${2:?usage: test-threads.sh <container> <project>}
client=/var/lib/operator/client.toml

on() { docker exec -i "$c" "$@"; }
ctl() { on anastroctl --anastroconfig "$client" "$@"; }
sql() { on runuser -u postgres -- psql -d anastro -tAc "$1"; }

step() { printf '\n== %s\n' "$*" >&2; }
fail() {
  echo "FAIL: $*" >&2
  exit 1
}
wait_for() {
  local limit=$1 what=$2 i
  shift 2
  for ((i = 0; i < limit; i++)); do
    "$@" >/dev/null 2>&1 && return
    sleep 1
  done
  "$@" || fail "timed out after ${limit}s waiting for $what"
}
expect() { [ "$2" = "$1" ] || fail "$3: expected $(printf %q "$1"), got $(printf %q "$2")"; }
contains() { grep -qF -- "$1" <<<"$2" || fail "$3: no $(printf %q "$1") in: $2"; }
lacks() { ! grep -qF -- "$1" <<<"$2" || fail "$3: $(printf %q "$1") in: $2"; }
# A command's stdout in $out.
run() { out=$("$@"); }
active() { on systemctl is-active --quiet "$1"; }

# The thread's log, `<entry> <kind> <text>` a line.
log() { ctl thread get "$1" | sed -n '/^entries:$/,$p' | sed 1d; }
# The model's answers so far on the thread's branch: it ends every script
# with `done…` or a `say`.
answers() { log "$1" | awk '$2 == "assistant" { n++ } END { print n + 0 }'; }
more_answers() { [ "$(answers "$1")" -gt "$2" ]; }
# `ask <thread> <message> [<timeout>]`: send it, and wait for the answer and
# for the thread to settle.
ask() {
  local thread=$1 n
  n=$(answers "$thread")
  ctl thread send "$thread" "$2" >/dev/null
  answered "$thread" "$n" "${3:-180}"
}
answered() {
  wait_for "${3:-180}" "an answer on $1" more_answers "$1" "$2"
  ctl thread wait "$1" --timeout 60 >/dev/null
}
# A bash tool call's arguments.
bash_call() { jq -cn --arg m "$1" --arg c "$2" '{machine: $m, command: $c}'; }
# The entry of the first result line matching `pattern`, and its fs_after.
entry_of() { log "$1" | awk -v p="$2" '$2 == "result" && index($0, p) { print $1; exit }'; }
fs_after_of() { log "$1" | awk -v p="$2" '$2 == "result" && index($0, p)' | sed -n 's/.*fs_after \([0-9a-f]*\)\].*/\1/p' | head -1; }
machine_field() { ctl machine get "$1" | awk -v f="$2" '$1 == f { print $2 }'; }
# A command of the thread's is running in the machine: they sleep.
sleeping() { ctl machine exec "$1" --no-commit 'pgrep -x sleep'; }

step "the agents sidecar runs beside apid, and the fake model beside it (§14.9)"
wait_for 120 "anastro-agents" active anastro-agents.service
wait_for 60 "the fake model" active anastro-e2e-model.service

step "the fake model is the org's inference account, at a plain-http base URL (§17.1)"
on sh -c "echo e2e-model-key | anastroctl --anastroconfig $client --org e2e inference account add openai --label e2e-model --base-url http://127.0.0.1:7480/v1"
contains e2e-model "$(ctl --org e2e inference account list)" "inference list"

step "a thread makes a machine and runs committing bash calls in it (§14.3, §14.5)"
make=$(jq -cn '{name: "tm", cpus: 1, memory_mib: 512, disk_gib: 2}')
script="machine_create $make
bash $(bash_call tm 'echo one > /workspace/v; cat /workspace/v')
bash $(bash_call tm 'echo two > /workspace/v; cat /workspace/v')"
out=$(ctl thread create --project "$project" --title e2e "$script")
echo "$out"
thread=$(awk '{ print $1 }' <<<"$out")
answered "$thread" 0 300
ctl thread get "$thread"
show=$(log "$thread")
contains "call       machine_create" "$show" "the log's machine_create call"
contains "result     machine_create: created tm" "$show" "machine_create's result"
contains "result     bash: one" "$show" "the first bash result"
contains "result     bash: two" "$show" "the second bash result"
contains "assistant  done: two" "$show" "the answer"
expect "$thread" "$(machine_field tm thread)" "tm's thread"
expect running "$(machine_field tm state)" "tm's state"
contains "thread $thread" "$(ctl machine get tm)" "tm's creator"
tm=$(machine_field tm id)
one=$(fs_after_of "$thread" "bash: one")
two=$(fs_after_of "$thread" "bash: two")
[ -n "$one" ] && [ -n "$two" ] && [ "$one" != "$two" ] || fail "fs_after in the results: $one, $two"
expect "$two" "$(machine_field tm head)" "tm's head"

step "each committing call linked its snapshot to its entry, in the head CAS's transaction (§14.5)"
links=$(sql "select snapshot_id from threads.checkpoint_links where thread_id = '$thread' order by entry_id")
expect "$(printf '%s\n%s' "$one" "$two")" "$links" "the thread's links"

step "a person's committing command in the thread's machine is an entry in its log, linked to its snapshot (§14.5)"
ctl machine exec tm 'echo by-hand > /workspace/h' >/dev/null
told() { log "$thread" | grep -F activity | grep -qF 'ran `echo by-hand > /workspace/h` in machine `tm` (exit code 0), changing its files.'; }
wait_for 30 "the activity entry" told
hand=$(machine_field tm head)
[ "$hand" != "$two" ] || fail "the command's checkpoint didn't move tm's head"
links=$(sql "select snapshot_id from threads.checkpoint_links where thread_id = '$thread' order by entry_id")
expect "$(printf '%s\n%s\n%s' "$one" "$two" "$hand")" "$links" "the thread's links, with the person's change"
expect 0 "$(sql "select count(*) from threads.activity_outbox")" "actions waiting in the outbox"

step "the model calls went through the inference gateway, as the thread (§17.3)"
calls=$(sql "select count(*) from inference.usage where thread_id = '$thread' and outcome = 'ok'")
[ "$calls" -ge 4 ] || fail "only $calls model calls recorded for the thread"
contains chatcmpl "$(on journalctl -u anastro-e2e-model --no-pager)" "the fake model's log"

step "rollback: the thread and tm go back to the first call (§14.7)"
e1=$(entry_of "$thread" "bash: one")
out=$(ctl thread rollback "$thread" "$e1")
echo "$out"
contains "restored" "$out" "tm's outcome"
wait_for 180 "tm remounted at $one" sh -c "docker exec $c anastroctl --anastroconfig $client machine exec tm --no-commit 'cat /workspace/v' 2>/dev/null | grep -qx one"
expect "$one" "$(machine_field tm head)" "tm's head after the rollback"
show=$(log "$thread")
contains "result     bash: one" "$show" "the log up to the entry"
lacks "bash: two" "$show" "the log after the rollback"
contains "left at entry $e1" "$(ctl thread get "$thread")" "the side branch"

step "steering, next_round: the message joins after the running call (§14.6)"
n=$(answers "$thread")
ctl thread send "$thread" "bash $(bash_call tm 'sleep 8; echo first-done')
say never" >/dev/null
wait_for 60 "sleep 8 running" sleeping tm
ctl thread steer "$thread" "say steered-next" >/dev/null
answered "$thread" "$n"
show=$(log "$thread")
contains "result     bash: first-done" "$show" "the call the steer waited for"
contains "assistant  steered-next" "$show" "the steered answer"
lacks "assistant  never" "$show" "the rest of the first message"

step "steering, interrupt: SIGINT to the running call, its leftovers checkpointed, then the message (§14.6)"
n=$(answers "$thread")
ctl thread send "$thread" "bash $(bash_call tm 'echo started >> /workspace/log; sleep 120; echo finished >> /workspace/log')" >/dev/null
wait_for 60 "sleep 120 running" sleeping tm
ctl thread steer "$thread" --mode interrupt "bash $(bash_call tm 'echo steered >> /workspace/log; cat /workspace/log')" >/dev/null
answered "$thread" "$n"
show=$(log "$thread")
contains 'result     bash: started\nsteered' "$show" "the steered call's result"
run ctl machine exec tm --no-commit 'cat /workspace/log'
expect "$(printf 'started\nsteered')" "$out" "the log file"
expect "interrupted|t" "$(sql "select status, fs_after is not null from machines.bash_runs where machine_id = '$tm' and command like '%sleep 120%'")" "the interrupted call's record"

step "a restarted sidecar resumes the thread, and doesn't run the command again (§14.10)"
n=$(answers "$thread")
ctl thread send "$thread" "bash $(bash_call tm 'echo x >> /workspace/runs; sleep 30; echo late >> /workspace/runs')
bash $(bash_call tm 'cat /workspace/runs')" >/dev/null
wait_for 60 "sleep 30 running" sleeping tm
on systemctl restart anastro-agents.service
answered "$thread" "$n" 240
show=$(log "$thread")
contains "assistant  done: x" "$show" "the answer after the restart"
expect 1 "$(sql "select count(*) from machines.bash_runs where machine_id = '$tm' and command like '%sleep 30%'")" "runs of the interrupted command"
run ctl machine exec tm --no-commit 'cat /workspace/runs'
expect x "$out" "what the command wrote"

apid_restart() {
  local how=$1 file=$2 n
  n=$(answers "$thread")
  ctl thread send "$thread" "bash $(bash_call tm "echo y >> /workspace/$file; sleep 20")
bash $(bash_call tm "cat /workspace/$file")" >/dev/null
  wait_for 60 "sleep 20 running" sleeping tm
  case $how in
  restart) on systemctl restart anastro-apid.service ;;
  kill) on systemctl kill -s KILL anastro-apid.service ;;
  esac
  wait_for 60 "apid's health" on sh -c "curl -sf http://127.0.0.1:7443/healthz | jq -e '.database == \"ok\"'"
  answered "$thread" "$n" 240
  contains "done: y" "$(log "$thread" | awk '$2 == "assistant"' | tail -1)" "the answer after apid's $how"
  expect 1 "$(sql "select count(*) from machines.bash_runs where machine_id = '$tm' and command like '%$file; sleep 20%'")" "runs of the command"
  run ctl machine exec tm --no-commit "cat /workspace/$file"
  expect y "$out" "what the command wrote"
}

step "apid restarting mid-command finishes the call first (§14.10)"
apid_restart restart apid-restart
expect exited "$(sql "select status from machines.bash_runs where machine_id = '$tm' and command like '%apid-restart; sleep 20%'")" "the call's record"

step "apid killed mid-command: started again, it marks the call interrupted, which the sidecar's retry gets; nothing runs twice (§14.10)"
apid_restart kill apid-kill
expect interrupted "$(sql "select status from machines.bash_runs where machine_id = '$tm' and command like '%apid-kill; sleep 20%'")" "the call's record"
contains "[interrupted]" "$(log "$thread" | sed -n '/apid-kill; sleep 20/,$p')" "the call's result"

step "fork: a new thread with a stopped copy of tm as it was at the first call (§14.7)"
out=$(ctl thread fork "$thread" "$e1" --title e2e-fork)
echo "$out"
fork=$(awk 'NR == 1 { print $1 }' <<<"$out")
copy=$(sed -n 's/.*: copied as \([0-9a-f-]*\)$/\1/p' <<<"$out")
[ -n "$copy" ] || fail "no copy of tm in: $out"
cname=$(machine_field "$copy" name)
expect "$fork" "$(machine_field "$copy" thread)" "the copy's thread"
expect stopped "$(machine_field "$copy" state)" "the copy before the fork uses it"
expect "$one" "$(machine_field "$copy" head)" "the copy's head"
ask "$fork" "bash $(bash_call "$cname" 'cat /workspace/v; echo fork > /workspace/v')" 300
contains "result     bash: one" "$(log "$fork")" "the fork's bash on its copy"
expect running "$(machine_field "$copy" state)" "the copy once used"
run ctl machine exec tm --no-commit 'cat /workspace/v'
expect one "$out" "tm after the fork wrote its copy"
contains "forked from  $thread at entry $e1" "$(ctl thread get "$fork")" "the fork's origin"

step "sub-agents: the thread's agent starts one with a copy of its machine, and waits for its answer (§14.16)"
head=$(machine_field tm head)
n=$(answers "$thread")
ctl thread send "$thread" "agent_spawn $(jq -cn '{task: "say ported-by-the-sub-agent", title: "e2e sub-agent"}')" >/dev/null
answered "$thread" "$n"
sub=$(sql "select id from threads.threads where spawned_by = '$thread'")
[ -n "$sub" ] || fail "no sub-agent of $thread"
expect "$head" "$(sql "select b.head from machines.machines m join dwfs.branches b on b.id = m.branch_id where m.thread_id = '$sub' and m.destroyed_at is null")" "its copy of tm, at tm's head"
expect "$thread" "$(machine_field tm thread)" "tm, still the thread's"
wait_for 180 "the sub-agent's answer" sh -c "docker exec $c anastroctl --anastroconfig $client thread get $sub | grep -q 'assistant  ported-by-the-sub-agent'"
n=$(answers "$thread")
ctl thread send "$thread" "agent_wait $(jq -cn --arg id "$sub" '{ids: [$id]}')" >/dev/null
answered "$thread" "$n"
contains "e2e sub-agent ($sub)" "$(log "$thread")" "agent_wait's report"
contains "ported-by-the-sub-agent" "$(log "$thread")" "the sub-agent's answer, in the parent"
subcopy=$(sql "select id from machines.machines where thread_id = '$sub' and destroyed_at is null")
ctl machine delete "$subcopy" >/dev/null

step "agents in a machine reach the gateway once the project lets them, with a token that works only from inside it (§17.4)"
status_of() { ctl machine exec tm --no-commit "curl -s -o /dev/null -w '%{http_code}' $* http://127.0.0.1:7446/v1/inference/models"; }
run ctl machine exec tm --no-commit 'echo "[${OPENAI_API_KEY:-none}]"'
expect "[none]" "$out" "OPENAI_API_KEY before the project lets its machines have one"
run status_of
expect 401 "$out" "the gateway from inside the machine, without a token"
run ctl machine exec tm --no-commit "curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:7446/v1/projects"
expect 404 "$out" "the rest of apid's API from inside the machine"
ctl --org e2e project set --project "$project" --machine-tokens true
models() { ctl machine exec tm --no-commit 'curl -sf "$OPENAI_BASE_URL/models" -H "Authorization: Bearer $OPENAI_API_KEY"' | grep -qF '"id":"e2e"'; }
wait_for 120 "the machine's token" models
run ctl machine exec tm --no-commit 'echo "$OPENAI_BASE_URL $ANTHROPIC_BASE_URL $OPENAI_API_KEY $ANTHROPIC_API_KEY"'
expect "http://127.0.0.1:7446/v1/inference http://127.0.0.1:7446/v1/inference/anthropic [secret:machine-token] [secret:machine-token]" "$out" "the machine's environment, its token scrubbed from output"
run ctl machine exec tm --no-commit 'curl -sf "$OPENAI_BASE_URL/chat/completions" -H "Authorization: Bearer $OPENAI_API_KEY" -H "content-type: application/json" -d "{\"model\":\"e2e\",\"messages\":[{\"role\":\"user\",\"content\":\"say from-the-machine\"}]}"'
contains from-the-machine "$out" "a model call from inside the machine"
expect "machine:$tm" "$(sql "select distinct principal from inference.usage where machine_id = '$tm'")" "the call's usage, as the machine"
# In base32, which output scrubbing doesn't know: outside the machine it's no use.
token=$(ctl machine exec tm --no-commit 'printf %s "$OPENAI_API_KEY" | base32 -w0' | on base32 -d)
expect 401 "$(on curl -s -o /dev/null -w '%{http_code}' -H "Authorization: Bearer $token" http://127.0.0.1:7443/v1/inference/models)" "the machine's token on apid's own listener"
ctl --org e2e project set --project "$project" --machine-tokens false
run status_of -H "'Authorization: Bearer $token'"
expect 403 "$out" "the machine's token once the project turns them off"

step "project notes, live: two editors at once, read back as Markdown, kept across apid's restart (§15.3)"
notes() { ctl --org e2e project notes --project "$project" "$@"; }
notes append "first from the lane" >/dev/null &
first=$!
notes append "second from the lane" >/dev/null
wait "$first" || fail "the first editor's append"
out=$(notes show 2>&1) || fail "notes show: $out"
contains "first from the lane" "$out" "the notes"
contains "second from the lane" "$out" "the notes"
contains "agents may not read them" "$out" "agent access, off by default"
wait_for 30 "the edits compacted once both editors left" sh -c "[ \"\$(docker exec $c runuser -u postgres -- psql -d anastro -tAc 'select count(*) from notes.project_note_updates')\" = 0 ]"
on systemctl restart anastro-apid.service
wait_for 60 "apid's health" on sh -c "curl -sf http://127.0.0.1:7443/healthz | jq -e '.database == \"ok\"'"
run notes show
contains "first from the lane" "$out" "the notes after apid's restart"
contains "second from the lane" "$out" "the notes after apid's restart"

step "the thread's agent reads the project's notes only once a person lets it (§15.3)"
n=$(answers "$thread")
ctl thread send "$thread" "project_notes {}" >/dev/null
answered "$thread" "$n"
contains "off for agents" "$(log "$thread" | grep project_notes | tail -1)" "the agent's read while they're off"
notes agents on >/dev/null
n=$(answers "$thread")
ctl thread send "$thread" "project_notes {}" >/dev/null
answered "$thread" "$n"
contains "second from the lane" "$(log "$thread" | grep 'result.*project_notes' | tail -1)" "the agent's read once allowed"

step "the threads' machines go"
for m in tm "$copy"; do
  ctl machine delete "$m" >/dev/null
done
for m in tm "$copy"; do
  wait_for 120 "$m gone" sh -c "docker exec $c anastroctl --anastroconfig $client machine get $m 2>&1 | grep -qE 'no machine named|destroyed'"
done
ctl thread archive "$thread" >/dev/null
ctl thread archive "$fork" >/dev/null

printf '\nkvm-e2e: thread checks passed\n' >&2
