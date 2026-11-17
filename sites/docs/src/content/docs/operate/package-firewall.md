---
title: Package firewall
description: How Linux workers check the npm and PyPI packages machines install, how to configure it, turn it off, and read what it did.
sidebar:
  order: 11
---

Agents install packages by name, often names they read somewhere, so a typosquat or a hijacked
release reaches a machine as easily as a real one. The package firewall sits between each Linux
machine and the internet, on its host. It leaves out package versions known to be malware and
versions newer than a cooldown, and refuses to download malware. Machines need no setup: they
reach `registry.npmjs.org` and `pypi.org` as before.

It's on by default. This page covers what it checks, its settings, turning it off for the cluster
or for one machine, reading its log, and what can break.

:::note[Not yet]
macOS workers aren't covered: their machines reach the registries directly. Allowlists, and
ecosystems other than npm and PyPI (Cargo, Go, RubyGems, Maven), aren't built either. The firewall
hasn't been run on real worker hardware yet.
:::

## What it checks

Every web connection a machine opens (TCP ports 80 and 443) goes through `anastro-egress`, a
service on its host. What happens next depends on the hostname:

| Hostname | What happens |
|---|---|
| `registry.npmjs.org`, `registry.npmjs.com`, `registry.yarnpkg.com` | Checked (npm) |
| `pypi.org`, `files.pythonhosted.org` | Checked (PyPI) |
| `cloudflare-ech.com` (Encrypted Client Hello, which hides the real name) | Refused |
| Anything else | Passed on untouched, and logged |

For the registry hosts, the firewall decrypts the connection with a certificate authority that
belongs to that machine alone and can vouch only for those five names. Then:

- **Malware:** versions [OSV](https://osv.dev) lists as malicious (a `MAL-` advisory, or
  CWE-506) are left out of the package's version list, and downloading one gets `403`.
- **Cooldown:** versions published less than a day ago (by default) are left out of the version
  list, so a new release waits a day before machines can install it. They can still be
  downloaded by exact URL.
- **Vulnerable versions** (known CVEs, not malware) are served and logged.
- npm's `latest` tag moves to the newest version left in, so `npm install <pkg>` still works
  when the newest release is held back.

Git dependencies, wheels from GitHub releases and other sources that aren't one of these
hostnames pass through unchecked.

QUIC (UDP 443) is dropped for every destination so clients fall back to TCP, where the firewall
can see them. Browsers and HTTP/3 clients do this on their own.

## What agents and people see

Nothing changes until a package is held back:

- A version inside the cooldown, or one that's malware, simply isn't in the list. Asking for it
  by version fails as a missing version would: `npm error notarget No matching version found`,
  or `pip`/`uv` reporting no matching distribution.
- Downloading a malware file gets `403`, with a body that says the package firewall refused it
  and names the advisory:

  ```text
  evil-pkg@1.0.0 is malware (MAL-2025-1234); the package firewall refused it
  ```

## Configure it

In `anastro.toml`, then `anastroctl cluster apply`:

```toml
[machines.package_firewall]
enabled = true                         # default
cooldown = "1d"                        # "0s" turns the cooldown off
cooldown_exempt = ["@acme/*", "acme-utils"]
fail_closed = false                    # what to do when OSV can't be reached
allow_machine_opt_out = false          # let a machine turn it off for itself

[machines.package_firewall.upstream]   # where packages come from
npm = "https://registry.npmjs.org/"
pypi = "https://pypi.org/simple/"
pypi_files = "https://files.pythonhosted.org/"
```

| Setting | Default | Effect |
|---|---|---|
| `enabled` | `true` | Run the firewall on Linux workers. See [Turn it off](#turn-it-off). |
| `cooldown` | `"1d"` | How old a version must be before machines see it, as a duration (`12h`, `2d`). `"0s"` turns it off. |
| `cooldown_exempt` | `[]` | Packages the cooldown skips: exact names, or prefixes ending in `*` (`@acme/*`). Use it for your own packages, which you want the minute you publish them. Malware is still checked. |
| `fail_closed` | `false` | When OSV can't be reached: `false` serves the package unchecked and logs a warning; `true` refuses with `503`. |
| `allow_machine_opt_out` | `false` | Let a machine created with `ANASTRO_PACKAGE_FIREWALL=off` skip the checks. See [For one machine](#for-one-machine). |
| `upstream.npm`, `upstream.pypi`, `upstream.pypi_files` | The public registries | Fetch from another registry, such as a mirror or a vendor's scanning proxy. Each must be an `http(s)` URL ending in `/`. |

Machines still use the public hostnames; only the firewall talks to the upstream. Credentials for
an upstream aren't supported yet.

## Turn it off

### For the whole cluster

```toml
[machines.package_firewall]
enabled = false
```

Apply it. Each worker's host agent restarts with plain NAT: nothing is redirected, decrypted or
logged, and machines reach the internet directly. Running machines keep running. The
`anastro-egress` service stays up, unused, until the node reboots.

Turning it back on works the same way. Machines started while it was off pass through unchecked
until they next start, since they weren't booted trusting their certificate authority.

### For one machine

Only if the cluster allows it. By default the cluster decides alone, and a machine's environment
can't change that. To let machines opt out, set:

```toml
[machines.package_firewall]
allow_machine_opt_out = true
```

Then create the machine with `ANASTRO_PACKAGE_FIREWALL=off` in its environment:

```sh
anastroctl machine create --project <project> --name builder --env ANASTRO_PACKAGE_FIREWALL=off
```

Or add the variable under **Environment variables** in **New machine**. The machine's registry
traffic passes through unchecked, but its connections still go through `anastro-egress` and are
still logged. A machine's environment is fixed once it's created, so to turn the firewall back
on, create another machine `--from` its latest snapshot without the variable.

Changing `allow_machine_opt_out` applies to running machines as soon as it's applied: turn it
back off and machines with the variable are checked again, without restarting them.

## Read what it did

The firewall logs to its service's journal on each worker:

```sh
anastroctl node logs -n w1 egress -f
```

| Message | Meaning |
|---|---|
| `connection` | A connection passed through, with the machine, `host`, destination, bytes `sent` and `received`, and `secs` |
| `checked` | A registry connection from a machine it checks |
| `left out` | A version hidden from a version list, with `reason`: `cooldown` or `malware: <ids>` |
| `refused` | A malware download (`403`), or one refused because OSV couldn't be reached and `fail_closed` is on (`503`) |
| `served with known vulnerabilities` | A download with known CVEs, and their IDs |
| `OSV unavailable: allowed unchecked` | OSV couldn't be reached, and `fail_closed` is off |
| `refused: encrypted client hello` | A connection that hid its hostname |
| `refused: a registry connection from no known machine` | A registry connection from an address the host agent hadn't listed |
| `TLS with the machine failed: does the client trust the machine's CA?` | A program in the machine that doesn't use the system certificates (below) |

Machines are named by ID: match it with `anastroctl machine list`.

## What can break

| Symptom | Cause | Fix |
|---|---|---|
| Certificate errors on the registry hosts only, from a Docker build inside a machine or a Nix download | The program uses its own certificate list, not the machine's | Mount or copy `/etc/ssl/certs/ca-certificates.crt` into the container, or, if the cluster allows it, use a machine with the firewall off |
| A release you published minutes ago can't be installed | The cooldown | Add the package to `cooldown_exempt`, or pin its exact URL |
| Open web connections drop on every machine on a worker | `anastro-egress` restarted (an upgrade, or `anastroctl node restart -n <node> egress`) | Clients that retry recover. A host agent restart doesn't drop them |
| A machine started before the firewall came on isn't checked | It doesn't trust its certificate authority yet | Restart it |
| Poetry installs a version that's inside the cooldown | Poetry reads PyPI's JSON API, which isn't filtered yet | None yet. Its downloads are still checked for malware |

Inside a machine, `SSL_CERT_FILE`, `NODE_EXTRA_CA_CERTS` and `REQUESTS_CA_BUNDLE` all point at
`/etc/ssl/certs/ca-certificates.crt`, which includes the machine's certificate authority. curl,
OpenSSL, uv, pip, Node, Bun, Go and Cargo use it without setup.

## How it works

The [package firewall spec](https://github.com/leftshiftlabs/anastro/blob/main/docs/package-firewall.md)
has the full design: the redirect rules, how each machine gets its own certificate authority and
keeps it through a live move, the OSV rules, and what's left to build.

## Next

[Recovery](/operate/recovery/).
