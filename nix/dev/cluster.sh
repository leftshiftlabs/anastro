#!/usr/bin/env bash
# Local VM cluster built from a config repo in nix/clusters/<name> (see docs: sites/docs/src/content/docs/contributing/local-clusters.md).
# VMs run in the background; state persists in .data/cluster until `destroy`.
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
state=$root/.data/cluster
dev=$root/.data/dev # shared into every VM at /anastro-dev
case "$(uname -m)" in
arm64 | aarch64) target=aarch64-unknown-linux-musl ;;
x86_64) target=x86_64-unknown-linux-musl ;;
esac
ssh_opts=(-o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR -o ConnectTimeout=3)

usage() {
  cat <<EOF
usage: just cluster <command>

  up [name]        build and boot nix/clusters/<name> (default: ha)
  down             power off all VMs (state is kept)
  destroy          power off and delete all VM state
  status           node, process, ports and apid health
  deploy           rebuild anastrod for Linux and restart it on every node
  ssh <node> [cmd] root shell on a node (or run cmd)
  console <node>   follow a node's serial console
  crash <node>     hard-kill a node's VM (failover testing)
  start <node>     boot a stopped node again

Ports on 127.0.0.1, node n (1-based, name order): ssh 2220+n, apid 8440+n, iroh 7450+n/udp.
`just ctl node status` talks to the nodes over iroh via .data/cluster/anastroconfig.toml.
`just ctl cluster apply` signs nix/clusters/<name>'s configs with the dev operator key.
EOF
}

die() {
  echo "cluster: $*" >&2
  exit 1
}

nodes() { [ -d "$state/vms" ] && ls "$state/vms" | sort; }

index() {
  local i=0 n
  for n in $(nodes); do
    i=$((i + 1))
    [ "$n" = "$1" ] && echo "$i" && return
  done
  die "no node $1 (nodes: $(nodes | xargs))"
}

alive() { [ -f "$state/$1/pid" ] && kill -0 "$(cat "$state/$1/pid")" 2>/dev/null; }

build_bin() {
  command -v cargo-zigbuild >/dev/null || die "cargo-zigbuild not found; run inside 'nix develop'"
  (cd "$root" && cargo zigbuild -p anastrod -p anastroctl --target "$target")
  mkdir -p "$dev"
  # Each build under a name of its own, the newest of which the VMs run
  # (node.nix): over 9p, a name a running process holds isn't looked up
  # again, so a build written or renamed over the last would run the old
  # one's pages (SIGSEGV at _start). The one before stays, for a VM still
  # running it. Without debug info, to keep them small.
  local b v objcopy=(llvm-objcopy)
  command -v llvm-objcopy >/dev/null || objcopy=(nix shell --inputs-from "$root" nixpkgs#llvm -c llvm-objcopy)
  v=$(date +%s)
  for b in anastrod anastroctl; do
    "${objcopy[@]}" --strip-debug "$root/target/$target/debug/$b" "$dev/.$b-$v" &&
      mv -f "$dev/.$b-$v" "$dev/$b-$v"
    rm -f "$dev/$b"
    ls -t "$dev/$b"-* | tail -n +3 | xargs rm -f
  done
  if [ -d "$root/web/dist" ]; then
    rm -rf "$dev/ui" && cp -R "$root/web/dist" "$dev/ui"
  fi
}

start_vde() {
  if [ -f "$state/vde.pid" ] && kill -0 "$(cat "$state/vde.pid")" 2>/dev/null; then return; fi
  command -v vde_switch >/dev/null || die "vde_switch not found; run inside 'nix develop'"
  rm -rf "$state/vde"
  vde_switch --sock "$state/vde" --dirmode 0700 --hub --daemon --pidfile "$state/vde.pid"
}

start_node() {
  local n=$1
  alive "$n" && return
  mkdir -p "$state/$n/xchg"
  # A GC root for the build this VM boots: its /nix/store is the host's, so if
  # `up` re-points vms/ later, the running VM's system must not be collected.
  nix-store --add-root "$state/$n/booted" --realise "$(readlink "$state/vms/$n")" >/dev/null
  (
    cd "$state/$n"
    TMPDIR=$state/$n USE_TMPDIR=1 SHARED_DIR=$state/$n/xchg \
      QEMU_VDE_SOCKET_1=$state/vde ANASTRO_DEV_DIR=$dev QEMU_OPTS="-nographic" \
      nohup "$state/$n/booted/bin/run-$n-vm" >"$state/$n/console.log" 2>&1 </dev/null &
    echo $! >"$state/$n/pid"
  )
  echo "started $n (ssh 127.0.0.1:$((2220 + $(index "$n"))), apid 127.0.0.1:$((8440 + $(index "$n"))))"
}

node_id() { ssh "${ssh_opts[@]}" -p $((2220 + $(index "$1"))) root@127.0.0.1 cat /var/lib/anastro-node/iroh.id 2>/dev/null; }

# This machine's device key becomes the first cluster admin (§18.3): apid applies
# /anastro-dev/bootstrap-admin while the cluster has no users.
write_bootstrap_admin() {
  mkdir -p "$dev"
  (cd "$root" && cargo run -q -p anastroctl -- --anastroconfig "$state/anastroconfig.toml" account device id) >"$dev/bootstrap-admin"
}

# A per-cluster operator key, next to the client file where anastroctl looks for it.
write_operator_key() {
  (cd "$root" && cargo run -q -p anastroctl -- --operator-key "$state/operator.key" cluster key operator) >/dev/null
}

prepare_repo() {
  local source=$1 public
  # Keep generated peer identities across successive builds and restarts.
  if [ -f "$state/repo/secrets.age" ]; then
    cp "$state/repo/secrets.age" "$state/cluster-secrets.age"
  fi
  rm -rf "$state/repo"
  cp -R "$source" "$state/repo"
  public=$(cd "$root" && cargo run -q -p anastroctl -- --operator-key "$state/operator.key" cluster key operator)
  sed -i.bak "s/GENERATE_WITH_ANASTROCTL_CLUSTER_KEY_OPERATOR/$public/" "$state/repo/anastro.toml"
  rm "$state/repo/anastro.toml.bak"
  if [ -f "$state/cluster-secrets.age" ]; then
    cp "$state/cluster-secrets.age" "$state/repo/secrets.age"
  fi
  (cd "$root" && cargo run -q -p anastroctl -- --identity "$root/nix/dev/age.key" \
    -C "$state/repo" cluster bundle init)
  cp "$state/repo/secrets.age" "$state/cluster-secrets.age"
}

# Each node's first config, signed with the dev operator key. machined adopts it
# on first boot (ANASTRO_CONFIG_SEED, nix/cluster.nix); later changes go through
# `just ctl cluster apply`.
write_seeds() {
  local cfg=$1 f n
  mkdir -p "$dev/seeds"
  for f in "$cfg"/nodes/*.toml; do
    n=$(basename "$f" .toml)
    (cd "$root" && cargo run -q -p anastroctl -- -C "$cfg" --operator-key "$state/operator.key" \
      cluster config sign -n "$n" -o "$dev/seeds/$n.json")
  done
}

# Client file for anastroctl (§5.5), from each node's endpoint ID.
write_anastroconfig() {
  local n i id out=$state/anastroconfig.toml
  {
    echo "current = \"$(cat "$state/name")\""
    echo "[contexts.$(cat "$state/name")]"
    echo "https_api = \"http://127.0.0.1:8441\""
    echo "nodes = ["
    for n in $(nodes); do
      i=$(index "$n")
      id=$(node_id "$n") || continue
      [ -n "$id" ] || continue
      echo "  { name = \"$n\", node_id = \"$id\", addrs = [\"127.0.0.1:$((7450 + i))\"] },"
    done
    echo "]"
  } >"$out"
}

# Nodes start sealed (§8): send each the secrets its config needs, from the
# cluster's secrets.age with the dev age identity (nix/dev/age.key).
unseal() {
  local cfg=$1 n
  echo "waiting for every node's endpoint ID..."
  for n in $(nodes); do
    for _ in $(seq 1 180); do
      [ -n "$(node_id "$n")" ] && break
      sleep 2
    done
  done
  write_anastroconfig
  for _ in $(seq 1 60); do
    (cd "$root" && cargo run -q -p anastroctl -- --anastroconfig "$state/anastroconfig.toml" \
      --identity "$root/nix/dev/age.key" -C "$cfg" cluster unseal) && return 0
    sleep 2
  done
  die "couldn't unseal the nodes"
}

health() { curl -sf --max-time 2 "http://127.0.0.1:$((8440 + $(index "$1")))/healthz" 2>/dev/null; }

cmd_up() {
  local name=${1:-ha} cfg
  cfg=$root/nix/clusters/$name
  [ -d "$cfg" ] || die "no cluster config at nix/clusters/$name"
  if [ -f "$state/name" ] && [ "$(cat "$state/name")" != "$name" ]; then
    die "state for cluster '$(cat "$state/name")' exists; run 'just cluster destroy' first"
  fi
  mkdir -p "$state"
  write_operator_key
  prepare_repo "$cfg"
  cfg=$state/repo
  (cd "$root" && cargo run -q -p anastroctl -- -C "$cfg" cluster validate)
  build_bin
  write_bootstrap_admin
  write_seeds "$cfg"
  nix build "$root#devClusters.$name" -o "$state/vms"
  echo "$name" >"$state/name"
  start_vde
  for n in $(nodes); do
    if alive "$n" && [ "$(readlink "$state/$n/booted" 2>/dev/null)" != "$(readlink "$state/vms/$n")" ]; then
      echo "cluster: $n is still running an older build; 'just cluster down && just cluster up' boots the new one" >&2
    fi
    start_node "$n"
  done
  unseal "$cfg"
  echo "waiting for apid on every node (consoles: just cluster console <node>)..."
  for n in $(nodes); do
    for _ in $(seq 1 180); do
      health "$n" | grep -q '"database":"ok"' && break
      sleep 2
    done
  done
  cmd_status
  echo "over iroh: just ctl node status"
}

cmd_status() {
  [ -f "$state/name" ] || die "no cluster; run 'just cluster up'"
  write_anastroconfig
  echo "cluster $(cat "$state/name")"
  local n i
  for n in $(nodes); do
    i=$(index "$n")
    if alive "$n"; then
      printf '  %-6s running  ssh :%s  apid :%s  iroh :%s/udp  %s\n' "$n" $((2220 + i)) $((8440 + i)) $((7450 + i)) "$(health "$n" || echo unreachable)"
    else
      printf '  %-6s stopped\n' "$n"
    fi
  done
}

cmd_ssh() {
  [ $# -ge 1 ] || die "usage: just cluster ssh <node> [cmd]"
  local n=$1
  shift
  exec ssh "${ssh_opts[@]}" -p $((2220 + $(index "$n"))) root@127.0.0.1 "$@"
}

cmd_deploy() {
  build_bin
  for n in $(nodes); do
    alive "$n" || continue
    ssh "${ssh_opts[@]}" -p $((2220 + $(index "$n"))) root@127.0.0.1 \
      'systemctl restart anastro-machined.service anastro-apid.service; systemctl try-restart anastro-relay.service' &&
      echo "restarted anastrod on $n"
  done
}

stop_node() {
  local n=$1 pid
  alive "$n" || return 0
  pid=$(cat "$state/$n/pid")
  ssh "${ssh_opts[@]}" -p $((2220 + $(index "$n"))) root@127.0.0.1 poweroff >/dev/null 2>&1 || true
  for _ in $(seq 1 30); do kill -0 "$pid" 2>/dev/null || break; sleep 1; done
  kill "$pid" 2>/dev/null || true
  rm -f "$state/$n/pid"
}

cmd_down() {
  for n in $(nodes); do stop_node "$n" & done
  wait
  [ -f "$state/vde.pid" ] && kill "$(cat "$state/vde.pid")" 2>/dev/null || true
  rm -f "$state/vde.pid"
  echo "stopped"
}

case "${1:-}" in
up) shift && cmd_up "$@" ;;
down) cmd_down ;;
destroy) cmd_down && rm -rf "$state" && echo "deleted $state" ;;
status) cmd_status ;;
deploy) cmd_deploy ;;
ssh) shift && cmd_ssh "$@" ;;
console) [ $# -eq 2 ] || die "usage: just cluster console <node>"; index "$2" >/dev/null; exec tail -n 200 -f "$state/$2/console.log" ;;
crash) [ $# -eq 2 ] || die "usage: just cluster crash <node>"; alive "$2" && kill -9 "$(cat "$state/$2/pid")" && rm -f "$state/$2/pid" && echo "crashed $2" ;;
start) [ $# -eq 2 ] || die "usage: just cluster start <node>"; start_vde; start_node "$2" ;;
*) usage ;;
esac
