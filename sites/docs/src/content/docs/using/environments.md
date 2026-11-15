---
title: Environments
description: What a machine boots with, how to add tools with Nix, and the workspace settings in .dwfs.toml.
sidebar:
  order: 4
---

Linux machines boot a base image with common developer tools. You add more in two ways: install
them inside the machine with Nix, or boot the machine from a **Nix environment** that already has
them. A `.dwfs.toml` file in the workspace then says what to keep out of snapshots, what to
rebuild and what to run at boot.

macOS machines use a separately provisioned Tart image. Their command user and workspace path
differ from Linux; see [Machines](/using/machines/).

## The base image

The base image is a read-only Linux root with:

- `bash`, coreutils, `findutils`, `diffutils`, `grep`, `sed`, `gawk`, `tar`, `gzip`, `xz`, `less`,
  `procps`, `which` and `ncurses`
- `git`, `git-lfs`, brokered `gh`, Chromium, `curl` and `wget`, with CA certificates
- `python3` and `uv`, `node` and `npm`, `gcc`, `make` and `pkg-config`
- `ripgrep`, `fd`, `jq`, `sqlite3`, `tree`, `file`, `patch`, `zip`, `unzip`, `zstd`, `bzip2` and
  `rsync`
- `ssh`, `nc`, `dig`, `ip`, `ss`, `lsof`, util-linux (`mount`, `lsblk`), `tmux`, `vim` and
  `nano`
- Nix, single-user, with flakes on and `https://cache.nixos.org` as its cache
- `git-credential-anastro` ([GitHub](/using/github/)) and `anastro-secret` ([Secrets](/using/secrets/))

There's no system-wide `pip`. Use uv: `uv venv && uv pip install <pkg>`, or
`uv run --with <pkg> <cmd>`. uv uses its own Python, so prebuilt wheels work. Prebuilt Linux
binaries (from a release page, npm or a wheel) run as they are: the image has
[nix-ld](https://github.com/nix-community/nix-ld) with common libraries.

Commands run as root in `/workspace`. Changes outside the workspace go to the machine's own disk:
they survive restarts and spin-downs, but they aren't in snapshots.

## Install tools inside a machine

Every machine has Nix, so you or the agent can add packages on the spot:

```sh
nix profile install nixpkgs#go          # stays installed across restarts
nix shell nixpkgs#rustc -c rustc -V     # just for one command
nix develop                             # a flake's dev shell, from the workspace
nix-shell -p jq
```

What Nix installs lives on the machine's disk, not in the workspace, so a rollback or fork doesn't
bring it back. `nixpkgs` is the nixpkgs the image was built from, already in the image, so it
isn't downloaded.

## Boot from a Nix environment

When every machine for a project should start with the same tools, build an environment: the base
image with more packages in it. Anastro's flake provides `lib.guestEnvironment` for this.

```nix
# flake.nix in a repository of your own
{
  inputs.anastro.url = "github:leftshiftlabs/anastro";

  outputs = { anastro, ... }:
    let
      python = system: anastro.lib.guestEnvironment {
        inherit system;
        name = "python";
        packages = pkgs: [ pkgs.python3 pkgs.uv pkgs.ruff ];
      };
    in {
      packages.x86_64-linux.python = python "x86_64-linux";
      packages.aarch64-linux.python = python "aarch64-linux";
    };
}
```

Build it for the architecture of your cluster's hosts.

### Build it in CI and push it to a cache

Hosts never build environments: they only fetch them, already built, from the binary caches your
operator lists in `[machines.nix]` (see [Configuration](/reference/configuration/)), signed by a key
the cluster trusts. So build each environment in CI and push it there:

```sh
nix build .#python
nix store sign --key-file cache-key.sec --recursive ./result
nix copy --to 's3://acme-nix-cache' ./result
```

Ask your operator which cache to push to and which signing key the cluster trusts.

### Use it

In the web UI, pick **Nix flake** under **Environment** in **New machine** and enter the reference.
From the CLI:

```sh
anastroctl machine create --project <project> --nix github:acme/envs#python
```

The agent's `machine_create` tool takes an environment too, so you can tell it which one to use.

- A reference the host fetched within the last hour boots as it is. After that the host fetches it
  again, so a branch that moved is picked up; if that fails, it boots the copy it has. Pin a commit
  (`github:acme/envs/<rev>#python`) for the same environment every time.
- A fetch that fails (not in a cache, an evaluation error) is the machine's error, retried with
  backoff.
- A reference into nixpkgs, such as `nixpkgs#python3`, is refused: it isn't a guest image. Leave
  the environment unset and install the package inside the machine instead.

## Project defaults

A project owner can save the default environment and required worker capabilities on the
**Machines** page, or through the CLI:

```sh
anastroctl project machine-defaults --project api --nix github:acme/envs#python
anastroctl project machine-defaults --project ios --macos --capability xcode
anastroctl project machine-defaults --project api               # show defaults
anastroctl machine create --project api --base --no-capabilities # explicit override
```

UI, CLI and agent-created machines inherit omitted fields. Defaults apply to new machines;
changing them does not rebuild existing machines. `--base` selects base Linux, and
`--no-capabilities` clears required capabilities.

## Workspace settings

A `.dwfs.toml` in the workspace root, committed with your code, configures the workspace:

```toml
format = 1

[exclude]
add     = ["coverage/", "*.log"]   # keep these out of snapshots
include = ["dist/"]                # snapshot a directory that's excluded by default

[[rebuild]]
name    = "deps"
when    = ["pnpm-lock.yaml"]
run     = "pnpm install --frozen-lockfile"
timeout = "10m"

[[service]]
name  = "web"
run   = "pnpm dev"
ready = { tcp = 3000 }

[[secret]]
name = "STRIPE_KEY"
env  = "STRIPE_KEY"
```

| Section | What it does |
|---|---|
| `[exclude]` | Excluded paths stay on the machine but aren't snapshotted. By default: `node_modules/`, `.venv/`, `venv/`, `__pycache__/`, `target/`, `.next/`, `.turbo/`, `dist/`, `build/`, `.gradle/` and `DerivedData/`. |
| `[[rebuild]]` | After each boot (create, resume, restore, rollback), runs the hook if its `when` files changed since it last succeeded. Commands wait for the hooks; terminals don't. |
| `[[service]]` | Starts in the background after each boot, waits up to 2 minutes for its `ready` check (`tcp` or `http`), and restarts after either a successful or failed exit with bounded backoff. Linux logs go to `/var/log/anastro/<name>.log`; macOS logs go to `/Users/anastro/Library/Logs/anastro/<name>.log`. |
| `[[secret]]` | Declares a secret the code needs ([Secrets](/using/secrets/)). |

Because excluded directories aren't in snapshots, a restored or forked machine doesn't have them;
a `[[rebuild]]` hook is how they come back.

:::note[Not yet]
Caching rebuilt directories between machines.
:::

## Next

- [Machines](/using/machines/): create and use them.
- The full design: [Layers, exclusions and `.dwfs.toml`](https://github.com/leftshiftlabs/anastro/blob/main/docs/spec.md#135-layers-exclusions-and-dwfstoml) in the spec.
