#!/usr/bin/env bash
# The KVM end-to-end lane (§16.3): two nodes of nix/kvm-e2e/repo running the
# node image's real services, each a NixOS container under systemd in Docker
# with /dev/kvm (Colima: vmType vz with nested virtualization). node1 is
# converged (controlplane + worker): machined adopts its signed config, and
# once the operator has unsealed it (the DWFS keys, from repo/secrets.age)
# starts Postgres, apid, keyd, schedd, dwfsd and the host agent, which boots
# real machines under Cloud Hypervisor with their workspaces mounted by dwfsd.
# node2 is worker-only (§2.3): just the host agent and dwfsd, which join
# node1's control plane once test.sh applies configs pinned to both nodes.
# test.sh drives them with anastroctl from inside node1. The workspaces store
# is S3 (RustFS on node1, at its lane address, with its credentials from
# secrets.age), or with --local-store a directory both nodes mount, or with
# --garage-store Garage on node1, a storage node (§12.5), which node2's dwfsd
# reaches through its machined's forwarder over iroh.
#
#   e2e.sh [--dev] [--local-store|--garage-store] [--smoke] [--keep]
#                                boot the nodes, run test.sh, remove the nodes;
#                                with --smoke only its first machine's boot,
#                                checkpoint and restore (minutes, not 90)
#   e2e.sh up [--dev] [--local-store|--garage-store] [--smoke]
#                                boot the nodes and leave them running
#   e2e.sh test                  run test.sh against the running nodes (once per up)
#   e2e.sh shell [-n node] [cmd...]  a root shell (or a command) in node1 (or node)
#   e2e.sh down                  remove the nodes (and the local store's volume)
#   e2e.sh clean                 remove the nodes, their volumes, image and network
#
# The system is .#legacyPackages.<arch>-linux.kvmE2e.node, with anastrod from
# the Nix package; --dev boots kvmE2e.devNode instead, which runs the
# anastrod and anastroctl `cargo zigbuild` makes (static, musl) from
# /anastro-e2e/bin, so a change needs no image or Nix package rebuild. The
# containers can't see /nix/store: the system's closure is copied into a
# volume, only the paths it doesn't have yet, which both nodes boot from.
# With --local-store, another volume is both nodes' /var/lib/anastro-objects:
# the cluster's `local` workspaces store, shared as a network filesystem
# would be.
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
here=$root/nix/kvm-e2e
state=$root/.data/kvm-e2e
share=$state/share
name=anastro-e2e
volume=anastro-e2e-nix
objects=anastro-e2e-objects
image=anastro-e2e:root
net=anastro-e2e
subnet=172.31.213.0/24
# Each node's container and address (repo/nodes/*.toml).
nodes=(node1 node2)
container() {
  case "$1" in
  node1) echo "$name" ;;
  node2) echo "$name-node2" ;;
  *) return 1 ;;
  esac
}
node_ip() {
  case "$1" in
  node1) echo 172.31.213.10 ;;
  node2) echo 172.31.213.11 ;;
  esac
}
die() {
  echo "e2e: $*" >&2
  exit 1
}
log() { echo "e2e: $*" >&2; }

case "$(docker info --format '{{.Architecture}}' 2>/dev/null)" in
aarch64 | arm64) arch=aarch64 ;;
x86_64 | amd64) arch=x86_64 ;;
"") die "no docker daemon (colima start)" ;;
*) die "unsupported docker architecture" ;;
esac

cargo_target=${CARGO_TARGET_DIR:-$root/target}

# The Mac's anastroctl, to sign the nodes' configs.
host_ctl() {
  (cd "$root" && cargo build -q -p anastroctl)
  "$cargo_target/debug/anastroctl" "$@"
}

build() {
  local dev=$1 attr=node system
  if [ "$dev" = 1 ]; then
    attr=devNode
    log "building anastrod and anastroctl for $arch-unknown-linux-musl"
    local zig=(cargo zigbuild)
    command -v cargo-zigbuild >/dev/null || zig=(nix develop "$root" -c cargo zigbuild)
    (cd "$root" && "${zig[@]}" -q -p anastrod -p anastroctl --target "$arch-unknown-linux-musl")
    mkdir -p "$share/bin"
    cp "$cargo_target/$arch-unknown-linux-musl/debug/anastrod" \
      "$cargo_target/$arch-unknown-linux-musl/debug/anastroctl" "$share/bin/"
  else
    rm -rf "${share:?}/bin"
  fi
  log "building the node (kvmE2e.$attr)"
  system=$(nix build --no-link --print-out-paths "$root#legacyPackages.$arch-linux.kvmE2e.$attr")
  echo "$system" >"$state/system"
}

# Copy what the volume lacks of the system's closure, and drop what it no
# longer needs.
sync_store() {
  local system
  system=$(cat "$state/system")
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

# Each node's first config, and what the operator inside node1 needs to
# unseal it: the repo (with secrets.age), the dev age identity and the
# operator key. The seeds aren't pinned to endpoints, which don't exist yet:
# test.sh applies pinned ones once node2 is to join. With the local store,
# filesystem.store names the directory instead; test.sh reads which from
# /anastro-e2e/store.
seed() {
  local store=$1 smoke=$2 node public file
  mkdir -p "$share/seeds"
  public=$(host_ctl --operator-key "$state/operator.key" cluster key operator)
  rm -rf "${share:?}/repo"
  cp -R "$here/repo" "$share/repo"
  sed -i.bak "s/GENERATE_WITH_ANASTROCTL_CLUSTER_KEY_OPERATOR/$public/" "$share/repo/anastro.toml"
  rm "$share/repo/anastro.toml.bak"
  if [ "$store" != s3 ]; then
    sed -i.bak "s/^store   = \"workspaces\"\$/store   = \"$store-workspaces\"/" "$share/repo/anastro.toml"
    rm "$share/repo/anastro.toml.bak"
    grep -q "^store   = \"$store-workspaces\"\$" "$share/repo/anastro.toml" ||
      die "couldn't point filesystem.store at the $store store"
  fi
  # The smoke run starts one small machine: workers that fit a laptop's
  # Colima (8 GiB), where the full lane's 6G with Postgres's share doesn't.
  if [ "$smoke" = 1 ]; then
    for file in "$share"/repo/nodes/*.toml; do
      grep -q '^max_memory = "6G"$' "$file" || die "no 6G worker limit in $file"
      sed -i.bak 's/^max_memory = "6G"$/max_memory = "3G"/' "$file"
      rm "$file.bak"
      grep -q '^max_memory = "3G"$' "$file" || die "couldn't lower the worker limit in $file"
    done
  fi
  # The garage store's gateway key and Garage's secrets (§12.5), in this
  # copy's bundle only. Otherwise the store goes: a writable garage store
  # runs Garage on storage nodes whether workspaces use it yet or not, and
  # its secrets are only made here.
  if [ "$store" = garage ]; then
    host_ctl --identity "$root/nix/dev/age.key" -C "$share/repo" cluster bundle init >/dev/null
  else
    awk '/^\[/ { skip = ($0 == "[storage.garage-workspaces]") } !skip' \
      "$share/repo/anastro.toml" >"$share/repo/anastro.toml.new"
    mv "$share/repo/anastro.toml.new" "$share/repo/anastro.toml"
    ! grep -q '^provider *= "garage"' "$share/repo/anastro.toml" ||
      die "couldn't take the garage store out of the $store lane's config"
  fi
  echo "$store" >"$share/store"
  echo "$smoke" >"$share/smoke"
  for node in "${nodes[@]}"; do
    host_ctl -C "$share/repo" --operator-key "$state/operator.key" \
      cluster config sign -n "$node" -o "$share/seeds/$node.json" >/dev/null
  done
  cp "$state/operator.key" "$share/operator.key"
  cp "$root/nix/dev/age.key" "$share/age.key"
}

# With the filesystem on, node1 needs dwfs/lease_signing_key (and keyd the
# root key), so it starts sealed until the operator sends them (§8.7), from
# the lane's secrets.age. The client file and keys are the operator's, which
# test.sh goes on using.
unseal() {
  local _ id="" c
  c=$(container node1)
  for _ in $(seq 1 60); do
    id=$(docker exec "$c" cat /var/lib/anastro-node/iroh.id 2>/dev/null) && [ -n "$id" ] && break
    sleep 1
  done
  [ -n "$id" ] || die "machined wrote no endpoint ID"
  docker exec -i "$c" sh -c '
    set -e
    mkdir -p /var/lib/operator
    install -m 600 /anastro-e2e/operator.key /var/lib/operator/operator.key
    install -m 600 /anastro-e2e/age.key /var/lib/operator/age.key
    printf "current = \"e2e\"\n[contexts.e2e]\nnodes = [{ name = \"node1\", node_id = \"%s\", addrs = [\"127.0.0.1:7444\"] }]\n" "$1" \
      >/var/lib/operator/client.toml
  ' sh "$id"
  # Until machined has adopted its seed, the node API has no config (404).
  local out
  for _ in $(seq 1 30); do
    out=$(docker exec "$c" anastroctl --anastroconfig /var/lib/operator/client.toml \
      -C /anastro-e2e/repo cluster unseal 2>&1) && {
      log "$out"
      return
    }
    sleep 2
  done
  die "couldn't unseal $c: $out"
}

# Boot a node's container and wait for its machined; with the local store,
# on the shared objects volume.
boot() {
  local node=$1 store=$2 c _ objs=()
  c=$(container "$node")
  [ "$store" = local ] && objs=(-v "$objects:/var/lib/anastro-objects")
  docker rm -f "$c" >/dev/null 2>&1 || true
  # Privileged: the host agent makes bridges, taps and nftables tables, mounts
  # the machines' capped filesystem on a loop device, and runs transient
  # units; Cloud Hypervisor needs /dev/kvm and /dev/net/tun. systemd wants
  # its own cgroup tree and a /run it didn't have to mount over. systemd
  # reboots a container by exiting, and Docker starts it again.
  docker run -d --name "$c" --hostname "$node" \
    --privileged --cgroupns=private --restart unless-stopped \
    --network "$net" --ip "$(node_ip "$node")" \
    --tmpfs /run:rw,exec,suid,mode=0755 --tmpfs /tmp:rw,exec,mode=1777 \
    -v "$volume:/nix" ${objs[@]+"${objs[@]}"} -v "$share:/anastro-e2e:ro" \
    --stop-signal SIGRTMIN+3 -e container=docker \
    "$image" "$(cat "$state/system")/init" >/dev/null
  log "booting $c"
  for _ in $(seq 1 120); do
    if docker exec "$c" systemctl is-active --quiet anastro-machined.service >/dev/null 2>&1; then
      log "$node's machined is up"
      return
    fi
    docker inspect -f '{{.State.Running}}' "$c" 2>/dev/null | grep -q true ||
      { docker logs "$c" 2>&1 | tail -50; die "$c exited"; }
    sleep 1
  done
  docker logs "$c" 2>&1 | tail -50
  die "$node's machined didn't start"
}

up() {
  local dev=0 store=s3 smoke=0 a node
  for a in "$@"; do
    case "$a" in
    --dev) dev=1 ;;
    --local-store) store=local ;;
    --garage-store) store=garage ;;
    --smoke) smoke=1 ;;
    *) die "unknown option $a" ;;
    esac
  done
  mkdir -p "$state"
  down
  build "$dev"
  sync_store
  root_image
  seed "$store" "$smoke"
  docker network inspect "$net" >/dev/null 2>&1 ||
    docker network create --subnet "$subnet" "$net" >/dev/null
  # A fresh store each time, like the nodes' own state (down removed it).
  [ "$store" = local ] && docker volume create "$objects" >/dev/null
  for node in "${nodes[@]}"; do
    boot "$node" "$store"
  done
  unseal
}

# The nodes, and the local store's volume with them.
down() {
  local node
  for node in "${nodes[@]}"; do
    docker rm -f "$(container "$node")" >/dev/null 2>&1 || true
  done
  docker volume rm "$objects" >/dev/null 2>&1 || true
}

journals() {
  local node
  for node in "${nodes[@]}"; do
    log "$node's journal:"
    docker exec "$(container "$node")" journalctl --no-pager -n 200 -o short-precise || true
  done
}

case "${1:-}" in
up)
  shift
  up "$@"
  ;;
test) "$here/test.sh" "$(container node1)" "$(container node2)" ;;
shell)
  shift
  c=$(container node1)
  if [ "${1:-}" = -n ]; then
    c=$(container "${2:?shell -n <node>}") || die "no node $2 (${nodes[*]})"
    shift 2
  fi
  if [ $# -eq 0 ]; then
    exec docker exec -it "$c" bash -l
  fi
  exec docker exec -i "$c" "$@"
  ;;
down) down ;;
clean)
  down
  docker volume rm "$volume" >/dev/null 2>&1 || true
  docker image rm "$image" >/dev/null 2>&1 || true
  docker network rm "$net" >/dev/null 2>&1 || true
  rm -rf "$state"
  ;;
"" | --*)
  opts=() keep=0
  for a in "$@"; do
    case "$a" in
    --keep) keep=1 ;;
    --smoke) opts+=("$a") ;;
    *) opts+=("$a") ;;
    esac
  done
  up ${opts[@]+"${opts[@]}"}
  status=0
  "$here/test.sh" "$(container node1)" "$(container node2)" || status=$?
  if [ "$status" -ne 0 ]; then
    log "failed"
    journals
  fi
  if [ "$keep" = 1 ]; then
    log "left $(container node1) and $(container node2) running (e2e.sh shell, e2e.sh down)"
  else
    down
  fi
  exit "$status"
  ;;
*) sed -n '2,/^set -euo/p' "$0" | sed '$d' | sed 's/^# \{0,1\}//' >&2 && exit 1 ;;
esac
