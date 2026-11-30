# Run `nix develop` (or direnv) first so postgres, node, pnpm etc. are on PATH.

pgdata := justfile_directory() / ".data/pg"
db_url := "postgres:///anastro?host=" + pgdata + "&user=anastro"
bin_dir := env("BIN_DIR", home_directory() / ".local/bin")

# Database tests (`#[sqlx::test]`) create a scratch database per test here.
export DATABASE_URL := env("DATABASE_URL", db_url)

default:
    @just --list

# Start a local Postgres in .data/pg (socket only, no TCP).
db-up:
    #!/usr/bin/env bash
    set -euo pipefail
    if [ ! -f "{{pgdata}}/PG_VERSION" ]; then
      mkdir -p "{{pgdata}}"
      initdb -D "{{pgdata}}" -U anastro --auth=trust >/dev/null
    fi
    # Room for a test binary's parallel #[sqlx::test]s beside the local stack's pools.
    pg_ctl -D "{{pgdata}}" -l "{{pgdata}}/log" -o "-k {{pgdata}} -c listen_addresses=''" -w status >/dev/null 2>&1 \
      || pg_ctl -D "{{pgdata}}" -l "{{pgdata}}/log" -o "-k {{pgdata}} -c listen_addresses='' -c max_connections=300" -w start
    psql "postgres:///postgres?host={{pgdata}}&user=anastro" -tAc "select 1 from pg_database where datname='anastro'" | grep -q 1 \
      || createdb -h "{{pgdata}}" -U anastro anastro

db-down:
    pg_ctl -D "{{pgdata}}" -w stop

db-reset: db-down
    rm -rf "{{pgdata}}"
    just db-up

# apid on 127.0.0.1:7443 (HTTP) with the local database; `just machined` serves it over iroh.
# The device ID in .data/iroh/bootstrap-admin (if any) becomes the first admin.
apid: db-up
    mkdir -p "{{justfile_directory()}}/.data/run"
    test -s "{{justfile_directory()}}/.data/run/agents.token" || (umask 077 && openssl rand -hex 32 > "{{justfile_directory()}}/.data/run/agents.token")
    cargo run -p anastrod -- apid --database-url "{{db_url}}" \
      --socket "{{justfile_directory()}}/.data/run/apid.sock" \
      --agent-socket "{{justfile_directory()}}/.data/run/agent.sock" \
      --host-dial-socket "{{justfile_directory()}}/.data/run/host-dial.sock" \
      --node-name local --node-id-file "{{justfile_directory()}}/.data/iroh/node.id" \
      --identities-file "{{justfile_directory()}}/.data/iroh/identities.json" \
      --bootstrap-admin-file "{{justfile_directory()}}/.data/iroh/bootstrap-admin" \
      --agents-url "http://127.0.0.1:7445" \
      --agents-token "$$(cat "{{justfile_directory()}}/.data/run/agents.token")" \
      --agents-socket "{{justfile_directory()}}/.data/run/apid-agents.sock"

# The node's iroh endpoint on 127.0.0.1:7444: the node API, and apid's API forwarded.
machined:
    cargo run -p anastrod -- machined --node-name local --iroh-listen 127.0.0.1:7444 \
      --iroh-key "{{justfile_directory()}}/.data/iroh/node.key" \
      --identities "{{justfile_directory()}}/.data/iroh/identities.json" \
      --apid-socket "{{justfile_directory()}}/.data/run/apid.sock" --iroh-allow-any \
      --apid-agent-socket "{{justfile_directory()}}/.data/run/agent.sock" \
      --host-dial-socket "{{justfile_directory()}}/.data/run/host-dial.sock" \
      --config-state "{{justfile_directory()}}/.data/iroh/config.json"

# The scheduler and reconcilers against the local database (leads while it holds the lock).
schedd: db-up
    cargo run -p anastrod -- schedd --database-url "{{db_url}}"

# Vite dev server for the UI (proxies the API to apid).
web:
    cd web && pnpm dev

# UI with HMR against your real cluster. Uses the current context unless named.
# Add --no-open to print the browser's sign-in link.
dev context="" *args:
    node web/dev.mjs browser "{{context}}" {{args}}

# The desktop app with UI HMR and Rust rebuilds, alongside the installed app.
dev-app context="" *args:
    node web/dev.mjs desktop "{{context}}" {{args}}

# Vite inside an Anastro machine, with API access over its terminal connection.
dev-machine machine context="" checkout="/workspace/anastro":
    node web/dev-machine.mjs "{{machine}}" "{{context}}" "{{checkout}}"

agents:
    mkdir -p "{{justfile_directory()}}/.data/run"
    test -s "{{justfile_directory()}}/.data/run/agents.token" || (umask 077 && openssl rand -hex 32 > "{{justfile_directory()}}/.data/run/agents.token")
    cd agents && ANASTRO_AGENTS_TOKEN="$$(cat ../.data/run/agents.token)" ANASTRO_APID_AGENTS_SOCKET="../.data/run/apid-agents.sock" pnpm dev

# The desktop app (desktop/, Tauri) on the client file's cluster. `just desktop web` serves the UI
# from a local build (web/dist) instead of the cluster's, with only the API from the cluster.
desktop ui="":
    {{ if ui == "web" { "cd web && pnpm build" } else { "true" } }}
    cd desktop && {{ if ui == "web" { "ANASTRO_DESKTOP_UI=" + justfile_directory() / "web/dist" } else { "" } }} cargo run

# The desktop app bundled (`cargo install tauri-cli`): Anastro.app and a .dmg on macOS, a .deb and
# an AppImage on Linux, in desktop/target/release/bundle. With desktop/.env (desktop/.env.example)
# the macOS app is signed with a Developer ID and notarized.
desktop-bundle:
    #!/usr/bin/env bash
    set -euo pipefail
    cd desktop
    set -a; [ ! -f .env ] || . ./.env; set +a
    cargo tauri build
    # Tauri notarizes the app inside the .dmg; the .dmg itself needs its own ticket.
    if [ "$(uname)" = Darwin ] && [ -n "${APPLE_API_KEY:-}" ]; then
      for dmg in target/release/bundle/dmg/*.dmg; do
        xcrun notarytool submit "$dmg" --key "$APPLE_API_KEY_PATH" --key-id "$APPLE_API_KEY" \
          --issuer "$APPLE_API_ISSUER" --wait
        xcrun stapler staple "$dmg"
      done
    fi

# Rebuild anastroctl and install it in ~/.local/bin (or $BIN_DIR).
cli:
    cargo build --release -p anastroctl
    install -d "{{bin_dir}}"
    install target/release/anastroctl "{{bin_dir}}/anastroctl"

# Rebuild the desktop app (unsigned), install it in ~/Applications and restart it (macOS).
app:
    #!/usr/bin/env bash
    set -euo pipefail
    cd desktop
    cargo tauri build --bundles app
    pkill -x anastro && while pgrep -x anastro >/dev/null; do sleep 0.2; done || true
    mkdir -p ~/Applications
    rm -rf ~/Applications/Anastro.app
    cp -R target/release/bundle/macos/Anastro.app ~/Applications/
    # Launch Services can refuse the launch (-600) while the old one is still going away.
    for _ in 1 2 3 4 5; do open ~/Applications/Anastro.app 2>/dev/null && exit; sleep 1; done
    open ~/Applications/Anastro.app

# Rebuild and install both the CLI and the desktop app.
local: cli app

# Before building a release: what has broken a rollout before. The node image (system closure)
# and the guest image build for `arch`, including the kernel config check and the Nix vendoring of
# git dependencies; the Rust tests (the guest's on Linux run in CI); and the apps' library for iOS,
# which the Mac build doesn't compile. `just preflight x86_64` needs an x86_64 Linux builder.
preflight arch="aarch64":
    #!/usr/bin/env bash
    set -euo pipefail
    echo "preflight: node system ({{arch}}, the KVM lane's, without production keys)"
    nix build --no-link -L .#legacyPackages.{{arch}}-linux.kvmE2e.node
    echo "preflight: guest image ({{arch}})"
    nix build --no-link -L .#legacyPackages.{{arch}}-linux.guest.base
    echo "preflight: config and release tests"
    cargo test -q -p anastro-config
    echo "preflight: the iOS app's library"
    if [ "$(uname)" = Darwin ]; then
      pnpm install --frozen-lockfile --filter @anastro/web >/dev/null
      pnpm --filter @anastro/web build >/dev/null 2>&1
      (cd desktop && SDKROOT=$(xcrun --sdk iphoneos --show-sdk-path) \
        cargo check -q --lib --target aarch64-apple-ios --features tauri/custom-protocol)
    else
      echo "  skipped: needs macOS and Xcode"
    fi
    echo "preflight: ok. Then boot real machines: just kvm-e2e --dev --smoke --garage-store"

# The iOS app (desktop/gen/apple): `just ios` in a simulator, `just ios build` for one. Needs Xcode
# and a simulator runtime matching its SDK (`cargo install tauri-cli`).
ios *args="dev":
    pnpm --filter @anastro/web build
    cd desktop && cargo tauri ios {{args}}

# The docs site (sites/docs) on :4321.
docs:
    pnpm install && pnpm dev:docs

# The landing page (sites/landing) on :5174.
landing:
    pnpm install && pnpm dev:landing

# The UI's smoke test: Playwright against apid serving the built UI, with the agents sidecar
# and a scratch database (web/e2e/stack.ts). Uses the installed Chrome (E2E_CHANNEL to change).
web-e2e: db-up
    cargo build -p anastrod -p anastroctl
    pnpm install --frozen-lockfile
    pnpm --filter @anastro/agents --filter @anastro/web build
    cd web && pnpm e2e

# Regenerate OpenAPI documents, config JSON Schema and TS clients.
codegen:
    cargo xtask codegen
    cd web && pnpm codegen
    cd agents && pnpm codegen

test *args: db-up
    cargo test --workspace {{args}}

# Bazel (docs/bazel.md): the Rust workspace's, the web UI's and the agents sidecar's tests from the
# shared cache, in parallel: `just bazel-test`, `just bazel-test //crates/api:machines`.
bazel-test *targets="//...": db-up
    bazelisk test {{targets}}

# Bazel's twin of `just check`: derived files, rustfmt, clippy, and every test.
bazel-check: db-up
    scripts/bazel-sync.sh --check
    bazelisk build --config=fmt --config=clippy //...
    bazelisk test //...

# Regenerate what Bazel derives from Cargo and pnpm; run after changing a Cargo.toml or a lockfile.
bazel-sync:
    scripts/bazel-sync.sh

# A node image with anastrod and anastroctl cross-built by Bazel (static, musl, the UI embedded),
# for a quick dev image: `just iso x86_64` (or aarch64; result-iso-<arch>). Needs a Linux builder of
# that architecture for the rest of the image. Releases build the binaries with Nix (nix/package.nix).
iso arch="x86_64":
    #!/usr/bin/env bash
    set -euo pipefail
    targets=(//crates/anastrod:anastrod_node //crates/anastroctl:anastroctl_node)
    bazelisk build --config=linux_{{arch}} "${targets[@]}"
    dir="{{justfile_directory()}}/.data/prebuilt-{{arch}}"
    mkdir -p "$dir"
    for b in anastrod anastroctl; do
      cp -fL "$(bazelisk cquery --config=linux_{{arch}} --output=files //crates/$b:${b}_node 2>/dev/null)" "$dir/$b"
    done
    ANASTRO_PREBUILT="$dir" nix build --impure -L \
      .#nixosConfigurations.dev-node-{{arch}}.config.system.build.developmentIso -o result-iso-{{arch}}

check: db-up
    scripts/check-rustsec.sh
    python3 scripts/test-check-rustsec-2024-0429.py
    cargo deny --locked --all-features --manifest-path Cargo.toml check -D warnings advisories licenses
    cargo deny --locked --all-features --manifest-path desktop/Cargo.toml check -D warnings advisories licenses
    scripts/run-rustsec-2024-0429-regression.sh
    CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0 cargo check --locked --workspace --all-targets --manifest-path desktop/Cargo.toml
    cargo fmt --all --check
    cargo clippy --workspace --all-targets -- -D warnings
    cargo xtask codegen --check
    cargo test --workspace
    cd web && pnpm typecheck && pnpm test
    cd agents && pnpm typecheck && pnpm test
    cd op-sdk && pnpm typecheck && pnpm test

fmt:
    cargo fmt --all

# The workspaces-store tests against a real S3-compatible store with STS
# (RustFS in Docker, §12.3): `storage test`'s checks and dwfs/1 uploads.
s3-test: db-up
    #!/usr/bin/env bash
    set -euo pipefail
    name=anastro-s3-test-$$
    docker run -d --rm --name "$name" -p 127.0.0.1::9000 \
      -e RUSTFS_ACCESS_KEY=anastro -e RUSTFS_SECRET_KEY=insecure-workspaces rustfs/rustfs:1.0.3 >/dev/null
    trap 'docker rm -f "$name" >/dev/null' EXIT
    port=$(docker port "$name" 9000/tcp | head -1 | cut -d: -f2)
    for _ in $(seq 30); do curl -s -o /dev/null "http://127.0.0.1:$port/" && break; sleep 1; done
    docker run --rm --network host -e AWS_ACCESS_KEY_ID=anastro -e AWS_SECRET_ACCESS_KEY=insecure-workspaces \
      -e AWS_DEFAULT_REGION=us-east-1 amazon/aws-cli --endpoint-url "http://127.0.0.1:$port" s3 mb s3://workspaces >/dev/null
    export ANASTRO_TEST_S3="http://127.0.0.1:$port workspaces anastro insecure-workspaces"
    cargo test -p anastro-objstore --test objstore a_real_s3_store
    cargo test -p anastro-api --test dwfs_store

# The garage store's gateway (§12.5) in front of a real Garage in Docker: it lays out a fresh
# Garage, makes the bucket and key, and passes the storage checks.
garage-test: db-up
    #!/usr/bin/env bash
    set -euo pipefail
    name=anastro-garage-test-$$
    mkdir -p .data && dir=$(mktemp -d "$PWD/.data/garage-test.XXXXXX")
    trap 'docker rm -f "$name" >/dev/null 2>&1; rm -rf "$dir"' EXIT
    token=$(openssl rand -hex 32)
    printf '%s\n' \
      'metadata_dir = "/var/lib/garage/meta"' 'data_dir = "/var/lib/garage/data"' 'db_engine = "lmdb"' \
      'replication_factor = 1' 'rpc_bind_addr = "[::]:3901"' 'rpc_public_addr = "127.0.0.1:3901"' \
      "rpc_secret = \"$(openssl rand -hex 32)\"" '[s3_api]' 's3_region = "garage"' 'api_bind_addr = "[::]:3900"' \
      '[admin]' 'api_bind_addr = "[::]:3903"' "admin_token = \"$token\"" \
      > "$dir/garage.toml"
    docker run -d --rm --name "$name" -p 127.0.0.1::3900 -p 127.0.0.1:3903:3903 \
      -v "$dir/garage.toml:/etc/garage.toml:ro" dxflrs/garage:v2.1.0 >/dev/null
    port() { docker port "$name" "$1/tcp" | head -1 | cut -d: -f2; }
    for _ in $(seq 30); do curl -sf "http://127.0.0.1:3903/health" >/dev/null 2>&1 && break; sleep 1; done
    export ANASTRO_TEST_GARAGE="http://127.0.0.1:$(port 3900) http://127.0.0.1:3903 $token"
    cargo test -p anastro-objects --test gateway a_real_garage -- --nocapture

# Local VM cluster from nix/clusters/<name>: `just cluster up ha`, `just cluster status`, ... (`just cluster` for help).
cluster *args:
    nix/dev/cluster.sh {{args}}

# anastroctl against the local VM cluster (or $ANASTROCONFIG): `just ctl node status`.
# Its config repo is the cluster's, nix/clusters/<name>, unless -C or $ANASTRO_CONFIG_DIR says otherwise.
ctl *args:
    #!/usr/bin/env bash
    set -euo pipefail
    state="{{justfile_directory()}}/.data/cluster"
    if [ -z "${ANASTROCONFIG:-}" ]; then
      export ANASTROCONFIG="$state/anastroconfig.toml"
      if [ -z "${ANASTRO_CONFIG_DIR:-}" ] && [ -f "$state/name" ]; then
        export ANASTRO_CONFIG_DIR="{{justfile_directory()}}/nix/clusters/$(cat "$state/name")"
      fi
    fi
    exec cargo run -q -p anastroctl -- {{args}}

# Check that image evaluation rejects unsafe public-key directories and keeps
# the caller directory and private fixture out of sanitizer closures.
secureboot-eval:
    nix/tests/secureboot-eval.sh

# Run a NixOS VM test from nix/tests (single, iso, ha).
# Each run has its own temp dir (VM state and the VLAN's sockets), so several
# can run at once; the driver is rooted so a GC can't take it mid-run; and on
# macOS the host stays awake, since VM clocks drift apart across a sleep.
# Run one VM test (nix/tests/<name>.py), safely beside others.
vm-test name:
    #!/usr/bin/env bash
    set -euo pipefail
    dir=$(mktemp -d "${TMPDIR:-/tmp}/anastro-vm-{{name}}.XXXXXX")
    trap 'rm -rf "$dir"' EXIT
    nix build .#vmTests.{{name}}.driver -o "$dir/driver"
    awake=$(command -v caffeinate >/dev/null && echo "caffeinate -i" || true)
    TMPDIR="$dir" $awake "$dir/driver/bin/nixos-test-driver" --no-interactive

# Same VMs with a Python REPL: start_all(), cp1.shell_interact(), cp1.crash(), test_script() ...
vm-repl name:
    nix run .#vmTests.{{name}}.driverInteractive -- --keep-vm-state

# Boot the guest image under Cloud Hypervisor in a container with /dev/kvm (Colima) and check anastro-guest.
kvm-test:
    nix/guest/kvm.sh test

# Run a static Linux binary from <dir> in the KVM container (crates/guest/src/testvm.rs boots guests there).
kvm-run dir *cmd:
    nix/guest/kvm.sh run {{dir}} {{cmd}}

# A converged node's and a worker-only node's real services, each in a container with /dev/kvm (Colima), driven with
# anastroctl through real machines that move between them, their workspaces on S3 (RustFS on node1): `just kvm-e2e`, `just kvm-e2e --dev` (zigbuild anastrod),
# `just kvm-e2e --local-store` (a directory store instead), `just kvm-e2e --smoke` (only a machine's boot, checkpoint and
# restore: what has broken a release before, in minutes), `just kvm-e2e up|test|shell|down|clean`.
kvm-e2e *args:
    nix/kvm-e2e/e2e.sh {{args}}

# Three converged nodes (cp1..cp3: controlplane + worker, Patroni + etcd), each in a container with /dev/kvm (Colima),
# so machines run too: `just kvm-cluster up|down|destroy|status|deploy|shell <node>|crash <node>|start <node>|ctl ...|ui|dev`.
kvm-cluster *args:
    nix/kvm-cluster/cluster.sh {{args}}

# The Linux-only unit tests in a Linux container (default: -p anastro-hostagent -p anastro-guest).
linux-test *args:
    nix/kvm-e2e/linux-test.sh {{args}}
