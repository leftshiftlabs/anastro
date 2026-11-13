#!/usr/bin/env bash
# The KVM dev cluster: nix/kvm-cluster/repo's three converged nodes (cp1..cp3,
# controlplane + worker), each the node image's services in a NixOS container
# under systemd in Docker with /dev/kvm (Colima: vmType vz with nested
# virtualization), as in the KVM end-to-end lane (nix/kvm-e2e). Patroni and
# etcd run across them, and so do machines, unlike in the VM dev cluster
# (nix/dev/cluster.sh), whose VMs have no /dev/kvm on a Mac.
#
# The nodes run the anastrod and anastroctl this script cross-builds (static,
# musl), the web UI from web/dist and the sidecar's sources, shared at
# /anastro-e2e: `deploy` puts new ones there and restarts them. Colima forwards TCP ports to the Mac but
# not UDP, so the Mac's anastroctl reaches each node through the iroh relay
# it runs, at 127.0.0.1:3350+n; apid's HTTP is at 127.0.0.1:8450+n. This
# machine's device key is the first admin, and the dev operator key signs the
# configs. The nodes' state is in their containers, kept until `destroy`.
#
#   cluster.sh up               build, boot (or start) the nodes and unseal them
#   cluster.sh down             stop the nodes (their state is kept)
#   cluster.sh destroy          remove the nodes and their state
#   cluster.sh status           each node, and apid's health
#   cluster.sh deploy           rebuild anastrod, anastroctl, the UI and the sidecar, restart every service running them
#   cluster.sh shell <node> [cmd...]  a root shell (or a command) on a node
#   cluster.sh crash <node>     kill a node's container (failover testing)
#   cluster.sh start <node>     start a stopped node again
#   cluster.sh ctl [args...]    anastroctl against the cluster
#   cluster.sh ui               the web UI, signed in as this device
#   cluster.sh dev              Vite's dev server (hot reload of web/src) on http://localhost:7482/, its API a running node's apid
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
repo=$root/nix/kvm-cluster/repo
state=$root/.data/kvm-cluster
share=$state/share
volume=anastro-kvm-nix
image=anastro-e2e:root
net=anastro-kvm
subnet=172.31.214.0/24
nodes=(cp1 cp2 cp3)
container() { echo "anastro-kvm-$1"; }
num() { echo "${1#cp}"; }
node_ip() { echo "172.31.214.1$(num "$1")"; }
client=$state/anastroconfig.toml

die() {
  echo "kvm-cluster: $*" >&2
  exit 1
}
log() { echo "kvm-cluster: $*" >&2; }
usage() { sed -n '2,/^set -euo/p' "$0" | sed '$d' | sed 's/^# \{0,1\}//' >&2 && exit 1; }

docker_arch() {
  case "$(docker info --format '{{.Architecture}}' 2>/dev/null)" in
  aarch64 | arm64) echo aarch64 ;;
  x86_64 | amd64) echo x86_64 ;;
  "") die "no docker daemon (colima start)" ;;
  *) die "unsupported docker architecture" ;;
  esac
}

cargo_target=${CARGO_TARGET_DIR:-$root/target}

ctl() {
  (cd "$root" && cargo build -q -p anastroctl)
  "$cargo_target/debug/anastroctl" "$@"
}

# The binaries, the UI and the agents sidecar the nodes run, each put in
# place by a rename, so a running one keeps its own file.
# With Bazel (bazelisk on PATH, docs/bazel.md) from its shared cache, else
# with cargo zigbuild and pnpm.
build_bin() {
  local arch=$1 b zig=(cargo zigbuild) bin ui agents
  log "building anastrod and anastroctl for $arch-unknown-linux-musl"
  mkdir -p "$share/bin"
  if command -v bazelisk >/dev/null; then
    local targets=(//crates/anastrod:anastrod //crates/anastroctl:anastroctl //web:dist //agents:dist)
    (cd "$root" && bazelisk build --config="linux_$arch" --noshow_progress --ui_event_filters=-info "${targets[@]}") ||
      die "bazel failed to build ${targets[*]}"
    bin=$root/bazel-out/linux_${arch}_musl-fastbuild/bin
    ui=$bin/web/dist
    agents=$bin/agents/dist/main.js
    for b in anastrod anastroctl; do
      cp "$bin/crates/$b/$b" "$share/bin/.$b.new"
      chmod u+w "$share/bin/.$b.new"
      mv -f "$share/bin/.$b.new" "$share/bin/$b"
    done
  else
    command -v cargo-zigbuild >/dev/null || zig=(nix develop "$root" -c cargo zigbuild)
    (cd "$root" && "${zig[@]}" -q -p anastrod -p anastroctl --target "$arch-unknown-linux-musl")
    for b in anastrod anastroctl; do
      cp "$cargo_target/$arch-unknown-linux-musl/debug/$b" "$share/bin/.$b.new"
      mv -f "$share/bin/.$b.new" "$share/bin/$b"
    done
    (cd "$root" && pnpm --filter @anastro/web --filter @anastro/agents build >/dev/null)
    ui=$root/web/dist
    agents=$root/agents/dist/main.js
  fi
  rm -rf "$share/.ui.new" && cp -R "$ui" "$share/.ui.new" && chmod -R u+w "$share/.ui.new"
  rm -rf "$share/ui" && mv "$share/.ui.new" "$share/ui"
  mkdir -p "$share/agents"
  cp "$agents" "$share/agents/.main.js.new" && chmod u+w "$share/agents/.main.js.new"
  mv -f "$share/agents/.main.js.new" "$share/agents/main.js"
}

# The system's closure in its own volume: what it lacks is copied in, and
# what the system no longer needs is dropped.
sync_store() {
  local system=$1
  nix path-info -r "$system" | sort >"$state/closure"
  docker volume create "$volume" >/dev/null
  docker run --rm -v "$volume:/nix" debian:bookworm-slim sh -c 'mkdir -p /nix/store && ls /nix/store' |
    sed 's|^|/nix/store/|' | sort >"$state/present"
  comm -23 "$state/closure" "$state/present" >"$state/missing"
  if [ -s "$state/missing" ]; then
    log "copying $(wc -l <"$state/missing" | tr -d ' ') store paths into $volume"
    sed 's|^/||' "$state/missing" |
      COPYFILE_DISABLE=1 tar --no-xattrs --no-mac-metadata -cf - -C / -T - |
      docker run --rm -i -v "$volume:/nix" debian:bookworm-slim tar -xf - -C /
  fi
  comm -13 "$state/closure" "$state/present" |
    docker run --rm -i -v "$volume:/nix" debian:bookworm-slim xargs -r rm -rf
}

# An empty root: NixOS makes the rest at activation.
root_image() {
  docker image inspect "$image" >/dev/null 2>&1 && return
  local empty
  empty=$(mktemp -d)
  tar -cf - -C "$empty" . |
    docker import --change "ENV PATH=/run/current-system/sw/bin" - "$image" >/dev/null
  rmdir "$empty"
}

# A new operator key for this test cluster, and each node's first config signed
# with it. This machine's device key becomes the first admin (§18.3).
seed() {
  local node public
  public=$(ctl --operator-key "$state/operator.key" cluster key operator)
  if [ -f "$share/repo/secrets.age" ]; then
    cp "$share/repo/secrets.age" "$state/cluster-secrets.age"
  fi
  rm -rf "${share:?}/repo"
  cp -R "$repo" "$share/repo"
  sed -i.bak "s/GENERATE_WITH_ANASTROCTL_CLUSTER_KEY_OPERATOR/$public/" "$share/repo/anastro.toml"
  rm "$share/repo/anastro.toml.bak"
  if [ -f "$state/cluster-secrets.age" ]; then
    cp "$state/cluster-secrets.age" "$share/repo/secrets.age"
  fi
  ctl --identity "$root/nix/dev/age.key" -C "$share/repo" cluster bundle init
  cp "$share/repo/secrets.age" "$state/cluster-secrets.age"
  mkdir -p "$share/seeds"
  for node in "${nodes[@]}"; do
    ctl -C "$share/repo" --operator-key "$state/operator.key" cluster config sign -n "$node" -o "$share/seeds/$node.json" >/dev/null
  done
  ctl --anastroconfig "$client" account device id >"$share/bootstrap-admin"
}

exists() { docker container inspect "$(container "$1")" >/dev/null 2>&1; }
running() { [ "$(docker inspect -f '{{.State.Running}}' "$(container "$1")" 2>/dev/null)" = true ]; }

# Privileged, with /dev/kvm, its own cgroup tree and /run, as the lane's
# nodes (nix/kvm-e2e/e2e.sh); its relay and apid published on the Mac's
# loopback. Its state is /var/lib, in a volume of its own, so a node on an
# older system is booted anew on the new one (sync_store has dropped the
# old one's paths by then).
boot() {
  local node=$1 system=$2 n c
  n=$(num "$node")
  c=$(container "$node")
  if exists "$node"; then
    if [ "$(docker inspect -f '{{index .Config.Labels "system"}}' "$c")" = "$system" ]; then
      running "$node" || docker start "$c" >/dev/null
      return
    fi
    log "rebooting $node into the new system"
    docker rm -f "$c" >/dev/null
  fi
  docker run -d --name "$c" --hostname "$node" --label "system=$system" \
    --privileged --cgroupns=private --restart unless-stopped \
    --network "$net" --ip "$(node_ip "$node")" \
    -p "127.0.0.1:$((3350 + n)):3340" -p "127.0.0.1:$((8450 + n)):7443" \
    --tmpfs /run:rw,exec,suid,mode=0755 --tmpfs /tmp:rw,exec,mode=1777 \
    -v "$volume:/nix" -v "$c-var:/var/lib" -v "$share:/anastro-e2e:ro" \
    --stop-signal SIGRTMIN+3 -e container=docker \
    "$image" "$system/init" >/dev/null
  log "booting $node"
}

node_id() { docker exec "$(container "$1")" cat /var/lib/anastro-node/iroh.id 2>/dev/null; }

# The client file (§5.5): each node by its endpoint ID, through its relay.
write_client() {
  local node id
  {
    echo 'current = "kvm"'
    echo '[contexts.kvm]'
    echo 'https_api = "http://127.0.0.1:8451"'
    echo 'nodes = ['
    for node in "${nodes[@]}"; do
      id=$(node_id "$node") || continue
      [ -n "$id" ] || continue
      echo "  { name = \"$node\", node_id = \"$id\", relay = \"http://127.0.0.1:$((3350 + $(num "$node")))\" },"
    done
    echo ']'
  } >"$client"
}

# Nodes start sealed (§8), and a sealed node runs no relay, so the operator
# inside cp1 sends each the secrets its config needs, over the containers'
# network: from repo/secrets.age with the dev age identity, both shared.
unseal() {
  local node _ out ids=()
  for node in "${nodes[@]}"; do
    for _ in $(seq 1 120); do
      [ -n "$(node_id "$node")" ] && break
      sleep 1
    done
    [ -n "$(node_id "$node")" ] || die "$node's machined wrote no endpoint ID (just kvm-cluster shell $node journalctl -u anastro-machined)"
    ids+=("{ name = \"$node\", node_id = \"$(node_id "$node")\", addrs = [\"$(node_ip "$node"):7444\"] }")
  done
  write_client
  cp "$state/operator.key" "$share/operator.key"
  cp "$root/nix/dev/age.key" "$share/age.key"
  docker exec -i "$(container cp1)" sh -c '
    set -e
    mkdir -p /var/lib/operator
    install -m 600 /anastro-e2e/operator.key /var/lib/operator/operator.key
    install -m 600 /anastro-e2e/age.key /var/lib/operator/age.key
    { echo "current = \"kvm\""; echo "[contexts.kvm]"; echo "nodes = [$1]"; } >/var/lib/operator/client.toml
  ' sh "$(IFS=,; echo "${ids[*]}")"
  for _ in $(seq 1 60); do
    out=$(docker exec "$(container cp1)" anastroctl --anastroconfig /var/lib/operator/client.toml \
      -C /anastro-e2e/repo cluster unseal 2>&1) && {
      log "$out"
      return
    }
    sleep 2
  done
  die "couldn't unseal the nodes: $out"
}

health() { curl -sf --max-time 2 "http://127.0.0.1:$((8450 + $(num "$1")))/healthz" 2>/dev/null; }

cmd_up() {
  local arch system node _
  arch=$(docker_arch)
  mkdir -p "$state"
  ctl -C "$repo" cluster validate >/dev/null
  build_bin "$arch"
  log "building the node (kvmE2e.cluster)"
  system=$(nix build --no-link --print-out-paths "$root#legacyPackages.$arch-linux.kvmE2e.cluster")
  sync_store "$system"
  root_image
  seed
  docker network inspect "$net" >/dev/null 2>&1 ||
    docker network create --subnet "$subnet" "$net" >/dev/null
  for node in "${nodes[@]}"; do
    boot "$node" "$system"
  done
  unseal
  log "waiting for apid on every node"
  for node in "${nodes[@]}"; do
    for _ in $(seq 1 180); do
      health "$node" | grep -q '"database":"ok"' && break
      sleep 2
    done
  done
  cmd_status
  log "the UI: just kvm-cluster ui"
}

cmd_status() {
  local node n
  for node in "${nodes[@]}"; do
    n=$(num "$node")
    if running "$node"; then
      printf '  %-4s running  relay :%s  apid :%s  %s\n' "$node" $((3350 + n)) $((8450 + n)) "$(health "$node" || echo unreachable)"
    elif exists "$node"; then
      printf '  %-4s stopped\n' "$node"
    else
      printf '  %-4s absent\n' "$node"
    fi
  done
}

# Every service that runs anastrod. The host agent adopts the machines
# still running; a restarted dwfsd drops their mounts, so they restart too.
cmd_deploy() {
  local node
  build_bin "$(docker_arch)"
  for node in "${nodes[@]}"; do
    running "$node" || continue
    docker exec "$(container "$node")" sh -c \
      'systemctl restart anastro-machined.service anastro-apid.service
       systemctl try-restart anastro-schedd.service anastro-keyd.service anastro-dwfsd.service anastro-hostagent.service anastro-relay.service anastro-agents.service' &&
      log "restarted anastrod on $node"
  done
}

node_arg() {
  local n
  for n in "${nodes[@]}"; do [ "$n" = "$1" ] && return; done
  die "no node $1 (${nodes[*]})"
}

case "${1:-}" in
up) cmd_up ;;
down)
  for node in "${nodes[@]}"; do docker stop "$(container "$node")" >/dev/null 2>&1 || true; done
  log "stopped"
  ;;
destroy)
  for node in "${nodes[@]}"; do
    docker rm -f "$(container "$node")" >/dev/null 2>&1 || true
    docker volume rm "$(container "$node")-var" >/dev/null 2>&1 || true
  done
  docker network rm "$net" >/dev/null 2>&1 || true
  docker volume rm "$volume" >/dev/null 2>&1 || true
  rm -rf "$state"
  log "deleted the nodes and $state"
  ;;
status) cmd_status ;;
deploy) cmd_deploy ;;
shell)
  [ $# -ge 2 ] || die "usage: shell <node> [cmd...]"
  node_arg "$2"
  c=$(container "$2")
  shift 2
  [ $# -eq 0 ] && exec docker exec -it "$c" bash -l
  exec docker exec -i "$c" "$@"
  ;;
crash)
  [ $# -eq 2 ] || die "usage: crash <node>"
  node_arg "$2"
  docker kill "$(container "$2")" >/dev/null && log "crashed $2"
  ;;
start)
  [ $# -eq 2 ] || die "usage: start <node>"
  node_arg "$2"
  docker start "$(container "$2")" >/dev/null && log "started $2"
  ;;
ctl)
  shift
  [ -f "$client" ] || die "no cluster; run 'just kvm-cluster up'"
  ANASTROCONFIG=$client ANASTRO_CONFIG_DIR=${ANASTRO_CONFIG_DIR:-$repo} \
    ANASTRO_AGE_IDENTITY=${ANASTRO_AGE_IDENTITY:-$root/nix/dev/age.key} ctl "$@"
  ;;
ui)
  [ -f "$client" ] || die "no cluster; run 'just kvm-cluster up'"
  ANASTROCONFIG=$client ctl ui
  ;;
dev)
  for node in "${nodes[@]}"; do
    running "$node" && break
  done
  running "$node" || die "no running node; run 'just kvm-cluster up'"
  log "web/src on http://localhost:7482/, the API from $node; sign in with 'just kvm-cluster ctl account session approve <code>'"
  cd "$root/web" && ANASTRO_API=http://127.0.0.1:$((8450 + $(num "$node"))) exec pnpm dev --port 7482 --strictPort
  ;;
*) usage ;;
esac
