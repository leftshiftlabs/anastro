#!/usr/bin/env bash
# The KVM end-to-end lane (§16.3): one converged node (nix/kvm-e2e/repo,
# controlplane + worker) running the node image's real services, as a NixOS
# container under systemd in Docker with /dev/kvm (Colima: vmType vz with
# nested virtualization). machined adopts the signed config, and once the
# operator has unsealed it (the DWFS keys, from repo/secrets.age) starts
# Postgres, apid, keyd, schedd, dwfsd and the host agent, which boots real
# machines under Cloud Hypervisor with their workspaces mounted by dwfsd;
# test.sh drives them with anastroctl from inside. The workspaces store is
# S3 (RustFS on the node, with its credentials from secrets.age), or with
# --local-store a directory on the node.
#
#   e2e.sh [--dev] [--local-store] [--keep]
#                            boot the node, run test.sh, remove the node
#   e2e.sh up [--dev] [--local-store]
#                            boot the node and leave it running
#   e2e.sh test              run test.sh against the running node
#   e2e.sh shell [cmd...]    a root shell (or a command) in it
#   e2e.sh down              remove the node
#   e2e.sh clean             remove the node, its store volume, image and network
#
# The system is .#legacyPackages.<arch>-linux.kvmE2e.node, with anastrod from
# the Nix package; --dev boots kvmE2e.devNode instead, which runs the
# anastrod and anastroctl `cargo zigbuild` makes (static, musl) from
# /anastro-e2e/bin, so a change needs no image or Nix package rebuild. The
# container can't see /nix/store: the system's closure is copied into a
# volume, only the paths it doesn't have yet.
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
here=$root/nix/kvm-e2e
state=$root/.data/kvm-e2e
share=$state/share
name=anastro-e2e
volume=anastro-e2e-nix
image=anastro-e2e:root
net=anastro-e2e
subnet=172.31.213.0/24
ip=172.31.213.10
# The dev operator key, trusted by repo/anastro.toml: publicly known.
operator_key=12120cf9a51739ba3610e8db086f453293ea695bcf8a4c50119d6e7a4ac1e8a6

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

# The Mac's anastroctl, to sign the node's config.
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

# The node's first config, and what the operator inside needs to unseal it:
# the repo (with secrets.age), the dev age identity and the operator key.
# With the local store, filesystem.store names the directory instead; test.sh
# reads which from /anastro-e2e/store.
seed() {
  local store=$1
  mkdir -p "$share"
  printf '%s' "$operator_key" | xxd -r -p >"$state/operator.key"
  chmod 600 "$state/operator.key"
  rm -rf "${share:?}/repo"
  cp -R "$here/repo" "$share/repo"
  if [ "$store" = local ]; then
    sed -i.bak 's/^store   = "workspaces"$/store   = "local-workspaces"/' "$share/repo/anastro.toml"
    rm "$share/repo/anastro.toml.bak"
    grep -q '^store   = "local-workspaces"$' "$share/repo/anastro.toml" ||
      die "couldn't point filesystem.store at the local store"
  fi
  echo "$store" >"$share/store"
  host_ctl -C "$share/repo" --operator-key "$state/operator.key" \
    config sign -n node1 -o "$share/seed.json" >/dev/null
  cp "$state/operator.key" "$share/operator.key"
  cp "$root/nix/dev/age.key" "$share/age.key"
}

# With the filesystem on, the node needs dwfs/lease_signing_key (and keyd the
# root key), so it starts sealed until the operator sends them (§8.7), from
# the lane's secrets.age. The client file and keys are the operator's, which
# test.sh goes on using.
unseal() {
  local _ id=""
  for _ in $(seq 1 60); do
    id=$(docker exec "$name" cat /var/lib/anastro-node/iroh.id 2>/dev/null) && [ -n "$id" ] && break
    sleep 1
  done
  [ -n "$id" ] || die "machined wrote no endpoint ID"
  docker exec -i "$name" sh -c '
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
    out=$(docker exec "$name" anastroctl --anastroconfig /var/lib/operator/client.toml \
      -C /anastro-e2e/repo unseal 2>&1) && {
      log "$out"
      return
    }
    sleep 2
  done
  die "couldn't unseal $name: $out"
}

up() {
  local dev=0 store=s3 a
  for a in "$@"; do
    case "$a" in
    --dev) dev=1 ;;
    --local-store) store=local ;;
    *) die "unknown option $a" ;;
    esac
  done
  mkdir -p "$state"
  docker rm -f "$name" >/dev/null 2>&1 || true
  build "$dev"
  sync_store
  root_image
  seed "$store"
  docker network inspect "$net" >/dev/null 2>&1 ||
    docker network create --subnet "$subnet" "$net" >/dev/null
  # Privileged: the host agent makes bridges, taps and nftables tables, mounts
  # the machines' capped filesystem on a loop device, and runs transient
  # units; Cloud Hypervisor needs /dev/kvm and /dev/net/tun. systemd wants
  # its own cgroup tree and a /run it didn't have to mount over.
  docker run -d --name "$name" --hostname node1 \
    --privileged --cgroupns=private \
    --network "$net" --ip "$ip" \
    --tmpfs /run:rw,exec,suid,mode=0755 --tmpfs /tmp:rw,exec,mode=1777 \
    -v "$volume:/nix" -v "$share:/anastro-e2e:ro" \
    --stop-signal SIGRTMIN+3 -e container=docker \
    "$image" "$(cat "$state/system")/init" >/dev/null
  log "booting $name"
  local _
  for _ in $(seq 1 120); do
    if docker exec "$name" systemctl is-active --quiet anastro-machined.service >/dev/null 2>&1; then
      log "machined is up"
      unseal
      return
    fi
    docker inspect -f '{{.State.Running}}' "$name" 2>/dev/null | grep -q true ||
      { docker logs "$name" 2>&1 | tail -50; die "$name exited"; }
    sleep 1
  done
  docker logs "$name" 2>&1 | tail -50
  die "machined didn't start"
}

down() {
  docker rm -f "$name" >/dev/null 2>&1 || true
}

case "${1:-}" in
up)
  shift
  up "$@"
  ;;
test) "$here/test.sh" "$name" ;;
shell)
  shift
  if [ $# -eq 0 ]; then
    exec docker exec -it "$name" bash -l
  fi
  exec docker exec -i "$name" "$@"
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
    *) opts+=("$a") ;;
    esac
  done
  up ${opts[@]+"${opts[@]}"}
  status=0
  "$here/test.sh" "$name" || status=$?
  if [ "$status" -ne 0 ]; then
    log "failed; the node's journal:"
    docker exec "$name" journalctl --no-pager -n 200 -o short-precise || true
  fi
  if [ "$keep" = 1 ]; then
    log "left $name running (e2e.sh shell, e2e.sh down)"
  else
    down
  fi
  exit "$status"
  ;;
*) sed -n '2,/^set -euo/p' "$0" | sed '$d' | sed 's/^# \{0,1\}//' >&2 && exit 1 ;;
esac
