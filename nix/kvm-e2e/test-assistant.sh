#!/usr/bin/env bash
# The KVM end-to-end lane's assistant checks (docs/assistant.md §14), after
# test-threads.sh's, whose fake model (fake-model.ts) is the org's inference
# account: its chat answers; a thread that finishes wakes one background run,
# and two that finish together wake one between them; a follow-up fires once
# across an apid that was down when it came due; a background run's write
# asks its person first and goes ahead once they approve; and an event from a
# project taken off its list before it ran is dropped. A run's script is its
# timer's note: the lines after the first, one tool call (`<tool> <json>`) or
# `say <text>` a line.
#
#   test-assistant.sh <container> <project>
set -euo pipefail

c=${1:?usage: test-assistant.sh <container> <project>}
project=${2:?usage: test-assistant.sh <container> <project>}
client=/var/lib/operator/client.toml

on() { docker exec -i "$c" "$@"; }
ctl() { on anastroctl --anastroconfig "$client" --org e2e "$@"; }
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

log() { on anastroctl --anastroconfig "$client" thread get "$1" | sed -n '/^entries:$/,$p' | sed 1d; }
runs() { ctl assistant runs --limit 50 --json; }
run_count() { runs | jq length; }
runs_are() { [ "$(run_count)" -ge "$1" ]; }
# The newest run's thread, once there are `n`.
run_n() {
  wait_for "${2:-120}" "background run $1" runs_are "$1"
  runs | jq -r '.[0].thread'
}
settled() { on anastroctl --anastroconfig "$client" thread wait "$1" --timeout "${2:-120}" >/dev/null; }
# A thread in the person's one-off project, where the assistant watches,
# that finishes with `say <word>`.
finished() {
  local out
  out=$(ctl thread create --one-off --title "$1" "say $2")
  awk '{ print $1 }' <<<"$out"
}
apid_up() { on sh -c "curl -sf http://127.0.0.1:7443/healthz | jq -e '.database == \"ok\"'"; }
inbox() { sql "select status || ' ' || coalesce(reason, '-') from assistant.inbox where subject = '$1' order by id"; }

step "the fake model is the org's inference account"
active() { on systemctl is-active --quiet "$1"; }
wait_for 120 "anastro-agents" active anastro-agents.service
wait_for 60 "the fake model" active anastro-e2e-model.service
# test-threads.sh links it; run on its own, this does.
if ! grep -qF e2e-model <<<"$(ctl inference account list)"; then
  on sh -c "echo e2e-model-key | anastroctl --anastroconfig $client --org e2e inference account add openai --label e2e-model --base-url http://127.0.0.1:7480/v1"
fi

step "the assistant turns on, with its chat in the person's one-off project"
ctl assistant on --timezone UTC
status=$(ctl assistant status --json)
assistant=$(jq -r .id <<<"$status")
home=$(jq -r .home_thread <<<"$status")
[ "$home" != null ] || fail "no home thread: $status"
# Shorter than the default 30 s, so each check waits less.
sql "update assistant.assistants set batch_window = interval '5 seconds' where id = '$assistant'" >/dev/null

step "its chat answers through the fake model"
contains "hello from its chat" "$(ctl assistant say --wait --timeout 180 'say hello from its chat')" "its chat's answer"
expect 0 "$(run_count)" "runs before any event"

step "a thread that finishes wakes one background run, which ends quietly"
t1=$(finished "e2e assistant one" one)
settled "$t1"
run1=$(run_n 1 120)
settled "$run1" 180
woke=$(runs | jq -c '[.[0].woke_on[] | .subject]')
expect "[\"thread:$t1\"]" "$woke" "what woke the first run"
expect "done thread:$t1" "$(sql "select status || ' ' || subject from assistant.inbox where subject = 'thread:$t1'")" "the event's inbox row"
expect 1 "$(run_count)" "runs after one event"

step "two threads that finish together wake one run between them"
sql "update assistant.assistants set batch_window = interval '25 seconds' where id = '$assistant'" >/dev/null
t2=$(finished "e2e assistant two" two)
t3=$(finished "e2e assistant three" three)
settled "$t2"
settled "$t3"
run2=$(run_n 2 180)
settled "$run2" 180
woke=$(runs | jq -c '[.[0].woke_on[] | .subject] | sort')
expect "$(jq -cn --arg a "thread:$t2" --arg b "thread:$t3" '[$a, $b] | sort')" "$woke" "what woke the second run"
sleep 10
expect 2 "$(run_count)" "runs after the batch"
sql "update assistant.assistants set batch_window = interval '5 seconds' where id = '$assistant'" >/dev/null

step "a follow-up that came due while apid was down fires once when it's back"
timer=$(ctl assistant timers add --in 65s "e2e follow-up across a restart" | awk '{ print $1 }')
contains "$timer" "$(ctl assistant timers ls)" "the follow-up"
on systemctl stop anastro-apid.service
due=$(($(date +%s) + 75))
while [ "$(date +%s)" -lt "$due" ]; do sleep 5; done
on systemctl start anastro-apid.service
wait_for 120 "apid's health" apid_up
run3=$(run_n 3 120)
settled "$run3" 180
expect 1 "$(sql "select count(*) from assistant.inbox where assistant_id = '$assistant' and subject = 'timer:$timer'")" "the follow-up's inbox rows"
expect "[\"timer:$timer\"]" "$(runs | jq -c '[.[0].woke_on[] | .subject]')" "what woke the third run"
expect 0 "$(sql "select count(*) from assistant.timers where id = '$timer'")" "the fired follow-up"
on systemctl restart anastro-apid.service
wait_for 120 "apid's health" apid_up
sleep 10
expect 3 "$(run_count)" "runs after another restart"

step "a background run's write to its person's thread asks first, and goes ahead once approved"
before=$(log "$t1" | grep -c ' assistant ' || true)
note="e2e write
thread_send $(jq -cn --arg id "$t1" '{id: $id, message: "say written by the assistant"}')"
ctl assistant timers add --in 61s "$note" >/dev/null
run4=$(run_n 4 150)
on anastroctl --anastroconfig "$client" thread wait "$run4" --status waiting --timeout 120 >/dev/null
# Whole outputs, then read: an early exit would cut the pipe (pipefail).
detail=$(on anastroctl --anastroconfig "$client" thread get "$run4")
approval=$(awk '$1 == "approval" && !seen { print $2; seen = 1 }' <<<"$detail")
[ -n "$approval" ] || fail "the run is waiting with no approval: $detail"
contains "thread_send" "$(awk '$1 == "approval"' <<<"$detail")" "the approval's tool"
# The events consumer writes it as the run starts waiting.
approval_notice() { ctl assistant notices --json | jq -e --arg r "$run4" 'any(.[]; .kind == "approval" and any(.links[]; .id == $r))'; }
wait_for 30 "the approval notice" approval_notice
lacks "written by the assistant" "$(log "$t1")" "the thread before it's approved"
on anastroctl --anastroconfig "$client" thread approve "$run4" "$approval" >/dev/null
wait_for 180 "the message in the thread" sh -c "docker exec -i $c anastroctl --anastroconfig $client thread get $t1 | grep -qF 'written by the assistant'"
settled "$t1" 180
[ "$(log "$t1" | grep -c ' assistant ' || true)" -gt "$before" ] || fail "the thread didn't answer the assistant's message"
settled "$run4" 180

step "an event from a project taken off its list before it ran is dropped"
sql "update assistant.assistants set projects = array_append(projects, '$project'::uuid), batch_window = interval '60 seconds' where id = '$assistant'" >/dev/null
out=$(on anastroctl --anastroconfig "$client" thread create --project "$project" --title "e2e assistant revoked" "say revoked")
t5=$(awk '{ print $1 }' <<<"$out")
settled "$t5"
wait_for 60 "the event's inbox row" sh -c "[ -n \"\$(docker exec -i $c runuser -u postgres -- psql -d anastro -tAc \"select 1 from assistant.inbox where subject = 'thread:$t5' and status = 'pending'\")\" ]"
sql "update assistant.assistants set projects = array_remove(projects, '$project'::uuid), batch_window = interval '5 seconds', updated_at = now() where id = '$assistant'" >/dev/null
sql "update assistant.inbox set available_at = now() where subject = 'thread:$t5'" >/dev/null
wait_for 60 "the event dropped" sh -c "docker exec -i $c runuser -u postgres -- psql -d anastro -tAc \"select status from assistant.inbox where subject = 'thread:$t5'\" | grep -qx dropped"
expect "dropped no_access" "$(inbox "thread:$t5")" "the revoked project's event"
sleep 10
expect 4 "$(run_count)" "runs after the dropped event"

step "turning it off deletes it, and its person's threads stay"
on anastroctl --anastroconfig "$client" --org e2e assistant off --yes >/dev/null
expect 0 "$(sql "select count(*) from assistant.assistants where id = '$assistant'")" "the assistant after off"
on anastroctl --anastroconfig "$client" thread get "$t1" >/dev/null || fail "its person's thread went with it"
