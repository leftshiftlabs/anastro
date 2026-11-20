---
title: Package firewall
description: How Linux workers check the npm, PyPI, crates.io, Go, RubyGems and Maven packages machines install, how to configure it, turn it off, and read what it did.
sidebar:
  order: 11
---

Agents install packages by name, often names they read somewhere, so a typosquat or a hijacked
release reaches a machine as easily as a real one. The package firewall sits between each Linux
machine and the internet, on its host. It leaves out package versions known to be malware and
versions newer than a cooldown, and refuses to download malware. Machines need no setup: they
reach `registry.npmjs.org`, `pypi.org`, `index.crates.io` and the rest as before.

It's on by default, and only the cluster config can turn it off. This page covers what it checks,
its settings, turning it off, reading its log, and what can break.

:::note[Not yet]
macOS workers aren't covered: their machines reach the registries directly. Allowlists aren't
built either. The firewall hasn't been run on real worker hardware yet.
:::

## What it checks

Every web connection a machine opens (TCP ports 80 and 443) goes through `anastro-egress`, a
service on its host. What happens next depends on the hostname:

| Hostname | What happens |
|---|---|
| `registry.npmjs.org`, `registry.npmjs.com`, `registry.yarnpkg.com` | Checked (npm) |
| `pypi.org`, `files.pythonhosted.org` | Checked (PyPI) |
| `index.crates.io`, `static.crates.io` | Checked (crates.io) |
| `proxy.golang.org` | Checked (Go) |
| `rubygems.org`, `index.rubygems.org` | Checked (RubyGems) |
| `repo.maven.apache.org`, `repo1.maven.org` | Checked (Maven Central) |
| `cloudflare-ech.com` (Encrypted Client Hello, which hides the real name) | Refused |
| Anything else | Passed on untouched, and logged |

For the registry hosts, the firewall decrypts the connection with a certificate authority that
belongs to that machine alone and can vouch only for those names. Then:

- **Malware:** versions [OSV](https://osv.dev) lists as malicious (a `MAL-` advisory, or
  CWE-506) are left out of the package's version list, and downloading one gets `403`.
- **Cooldown:** versions published less than a day ago (by default) are left out of the version
  list, so a new release waits a day before machines can install it. They can still be
  downloaded by exact URL.
- **Vulnerable versions** (known CVEs, not malware) are served and logged.
- npm's `latest` tag, and Maven's `<latest>` and `<release>`, move to the newest version left
  in, so an install still works when the newest release is held back.
- **crates.io:** a version inside the cooldown is marked yanked rather than left out, so a
  `Cargo.lock` that already has it still builds.
- **Go:** refusals are `403`, never `404`, which would make Go fetch the module from its
  repository instead. `@latest` for a module with no tagged release is refused while it's
  inside the cooldown.

Git dependencies, wheels from GitHub releases, other Maven repositories (Google's, the Gradle plugin
portal, JitPack), other Go proxies and other sources that aren't one of these hostnames pass
through unchecked.

A machine started before a registry was added to this list passes that registry through
unchecked, since its certificate authority can't vouch for the name. It gets a new one, and is
checked, the next time it starts.

QUIC (HTTP/3, UDP 443) works for every other host. The firewall reads the hostname from the
start of each QUIC handshake and drops the handshake when it's for one of these hosts, so the
client falls back to TCP, where it's checked. npm, pip, uv and the browsers do this on their own.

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
- If OSV can't be reached, registry requests that need a check fail with `503` and a body saying
  so, until it's back. Set `fail_open` to serve them unchecked instead.

## Configure it

In `anastro.toml`, then `anastroctl cluster apply`:

```toml
[machines.package_firewall]
enabled = true                         # default
cooldown = "1d"                        # "0s" turns the cooldown off
cooldown_exempt = ["@acme/*", "acme-utils"]
fail_open = false                      # what to do when OSV can't be reached

[machines.package_firewall.upstream]   # where packages come from
npm = "https://registry.npmjs.org/"
pypi = "https://pypi.org/simple/"
pypi_files = "https://files.pythonhosted.org/"
crates_index = "https://index.crates.io/"
crates = "https://static.crates.io/"
go = "https://proxy.golang.org/"
rubygems = "https://rubygems.org/"
maven = "https://repo.maven.apache.org/maven2/"
```

| Setting | Default | Effect |
|---|---|---|
| `enabled` | `true` | Run the firewall on Linux workers. See [Turn it off](#turn-it-off). |
| `cooldown` | `"1d"` | How old a version must be before machines see it, as a duration (`12h`, `2d`). `"0s"` turns it off. |
| `cooldown_exempt` | `[]` | Packages the cooldown skips: exact names, or prefixes ending in `*` (`@acme/*`). Use it for your own packages, which you want the minute you publish them. Malware is still checked. |
| `fail_open` | `false` | When OSV can't be reached: `false` refuses with `503`; `true` serves the package unchecked and logs a warning. |
| `upstream.npm`, `upstream.pypi`, `upstream.pypi_files`, `upstream.crates_index`, `upstream.crates`, `upstream.go`, `upstream.rubygems`, `upstream.maven` | The public registries | Fetch from another registry, such as a mirror or a vendor's scanning proxy. Each must be an `http(s)` URL ending in `/`. |

Machines still use the public hostnames; only the firewall talks to the upstream. Credentials for
an upstream aren't supported yet.

## Turn it off

```toml
[machines.package_firewall]
enabled = false
```

Apply it. Each worker's host agent restarts with plain NAT: nothing is redirected, decrypted or
logged, and machines reach the internet directly. Running machines keep running. The
`anastro-egress` service stays up, unused, until the node reboots.

This is the only switch. There's none for one machine or project, and a machine's environment
variables can't turn it off.

Turning it back on works the same way. Machines started while it was off pass through unchecked
until they next start, since they weren't booted trusting their certificate authority.

## Read what it did

What it refused for a machine shows in the machine's panel, under **Package firewall**: malware
downloads refused, malware versions left out of a package's list, and requests refused because
OSV couldn't be reached, newest first. Anyone who can see the machine sees them, and
`GET /v1/machines/{id}/package-refusals` returns the same list. Versions held back by the cooldown
aren't listed there; the log has them.

The firewall logs everything to its service's journal on each worker:

```sh
anastroctl node logs -n w1 egress -f
```

| Message | Meaning |
|---|---|
| `connection` | A connection passed through, with the machine, `host`, destination, bytes `sent` and `received`, and `secs` |
| `checked` | A registry connection from a machine it checks |
| `unchecked: the machine's CA predates this registry; it's checked once the machine restarts` | A machine started before this registry was added |
| `quic` | A QUIC handshake passed, with the machine, `host` and destination |
| `refused: QUIC to a registry or hidden, so it falls back to TCP` | A QUIC handshake for a registry host or `cloudflare-ech.com`, dropped |
| `left out` | A version hidden from a version list, with `reason`: `cooldown` or `malware: <ids>` |
| `refused` | A malware download (`403`), or one refused because OSV couldn't be reached (`503`) |
| `served with known vulnerabilities` | A download with known CVEs, and their IDs |
| `OSV unavailable: allowed unchecked` | OSV couldn't be reached, and `fail_open` is on |
| `refused: encrypted client hello` | A connection that hid its hostname |
| `refused: a registry connection from no known machine` | A registry connection from an address the host agent hadn't listed |
| `the QUIC queue: machines' QUIC is dropped until it's back` | The proxy couldn't read the QUIC queue; machines use TCP until it can |
| `TLS with the machine failed: does the client trust the machine's CA?` | A program in the machine that doesn't use the system certificates (below) |

Machines are named by ID: match it with `anastroctl machine list`.

## What can break

| Symptom | Cause | Fix |
|---|---|---|
| Certificate errors on the registry hosts only, from a Docker build inside a machine or a Nix download | The program uses its own certificate list, not the machine's | Mount or copy `/etc/ssl/certs/ca-certificates.crt` into the container |
| A release you published minutes ago can't be installed | The cooldown | Add the package to `cooldown_exempt`, or pin its exact URL |
| Open web connections drop on every machine on a worker | `anastro-egress` restarted (an upgrade, or `anastroctl node restart -n <node> egress`) | Clients that retry recover. Open QUIC connections aren't affected, and a host agent restart doesn't drop any |
| A client that only speaks QUIC can't reach the registries | QUIC to the registries is dropped, so clients use TCP | Use TCP for the registries |
| A machine started before the firewall came on isn't checked | It doesn't trust its certificate authority yet | Restart it |
| Installs fail with `503` and "couldn't reach OSV" | The worker can't reach `api.osv.dev` | Let workers reach it ([Ports](/reference/ports/)), or set `fail_open = true` |
| `bundle install` downloads the same `/info` files every time | Their versions were filtered, so they don't match RubyGems' checksums | Expected; only filtered gems are fetched again |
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
