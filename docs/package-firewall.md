# Package firewall

Status: built for Linux workers (phases 1 and 2 below), but not yet run in
a real machine. **Remaining work:**

- **Check it on the KVM cluster** (§8): a real `npm install`, `uv add` and
  `pip install` in a machine, a live move and a reboot restore with the
  firewall on, and the proxy's cost and what happens to machines'
  connections when it restarts.
- **macOS workers** (phase 3, §7). Not started.
- **Allowlists** (phase 4, §7). Not started.

Machines install packages from the public registries, and nothing used to
check what they fetched. An agent that runs `npm install` or `uv add` can
pull a typosquat or a hijacked release as easily as a person can, and more
often, since it acts on names it read somewhere. The package firewall sits in
each Linux worker's egress path. It leaves out versions known to be malware
and versions too new to have been looked at, and refuses malware downloads.
The machines don't need to be configured for it: they reach
`registry.npmjs.org` as they always did.

## 1. Goals and non-goals

### Goals

- Every machine's npm, PyPI, crates.io, Go, RubyGems and Maven Central
  traffic is checked by default, with nothing to configure in the machine
  and nothing to pay for.
- It can't be skipped from inside the machine by setting a registry URL,
  editing `/etc/hosts`, using another resolver, or dialing a registry's
  address directly. Lockfiles (`package-lock.json`, `uv.lock`) and tools
  nobody configured (pnpm, Bun, Poetry, `curl` of a tarball) go through it.
- Versions OSV reports as malware are refused, in metadata and as downloads.
- Versions published less than a cooldown ago are left out of metadata, so
  installs pick the release before. Most hijacked releases are caught and
  pulled within hours.
- A cluster can put a commercial or self-hosted firewall upstream (Socket,
  Endor, Veracode, JFrog, Nexus, pkggate), per ecosystem, without depending
  on any one vendor.

### Non-goals

- **Every way to get code.** Mirrors (npmmirror, Tsinghua), CDNs that serve
  npm files (unpkg, jsDelivr), `npm install github:…`, `pip install
  git+https://…` and wheels from GitHub releases aren't registry hostnames
  and pass through unchecked. So do SSH, VPNs and tunnels on other ports.
- Detecting malware nobody has reported yet. That is what vendor upstreams
  sell. The cooldown narrows the gap; it doesn't close it.
- Blocking vulnerable (as opposed to malicious) versions. Those are logged.

## 2. Where it runs

```
machine ──TCP :80/:443──▶ host nftables (prerouting: redirect)
                              │
                              ▼
                    anastrod egress  (10.213.0.1:7449, its own unit)
                      │ reads the SNI (or HTTP Host)
                      ├─ a registry host, machine trusts its CA ──▶ TLS terminated with the
                      │                                            machine's CA, checked, fetched
                      │                                            from the upstream (OSV for malware)
                      └─ anything else ────────────────────────▶ spliced to the original destination,
                                                                   bytes untouched, logged
```

- **The rules** (`crates/hostagent/src/net.rs`): with the firewall on, a
  `prerouting` chain redirects every new TCP connection a machine opens to
  port 80 or 443 to the proxy. Destinations that are the host's own, or that
  machines may never reach (private ranges, the host's LAN and routes), are
  left out of the redirect, so the existing forward and input rules still
  drop them. The input chain accepts the proxy's port only for redirected
  connections (`ct status dnat`), so a machine can't dial the proxy directly.
  QUIC's handshake packets go to a netfilter queue (below). IPv6 was
  already dropped.
- **The proxy** (`crates/egress`, `anastrod egress`, unit `anastro-egress`)
  is its own service, so a host agent restart doesn't cut machines'
  connections. It gets each connection's original destination
  (`SO_ORIGINAL_DST`) and identifies the machine by its source address. That
  is reliable because the bridge only takes a machine's frames from its own
  MAC and address. It reads up to 64 KiB, for at most 5 s, to find the
  hostname, then:
  - `cloudflare-ech.com` (an Encrypted Client Hello outer name, which hides
    the real one): refused.
  - One of the registry hosts below, from a machine that trusts its CA:
    served (§4).
  - A registry host from an address the host agent hasn't listed: refused.
    Unknown means not checked, so it fails closed.
  - Anything else, or anything it can't parse (no SNI, not TLS, a client
    that waits for the server): connected to the original destination,
    the bytes read so far replayed, then copied both ways. It never dials
    the host itself or a private range, whatever got past the rules.
- **QUIC** (UDP 443, `crates/egress/src/quic.rs`) isn't proxied. Only
  long-header packets (the first byte's top two bits set), which carry the
  handshake, are queued to the proxy (`queue num 7449`). The connection's
  data after the handshake is short-header and never leaves the kernel.
  - A client's Initial packets are encrypted with keys derived from the
    packet's own connection ID (RFC 9001 §5.2), so the proxy decrypts them
    and reads the ClientHello's SNI. QUIC v1 and v2 are read.
  - A flow's Initials are held until its whole ClientHello is in, then all
    passed or all dropped. A server never gets part of a ClientHello the
    proxy hasn't read, in any order the packets come.
  - A registry host or `cloudflare-ech.com` is dropped, so the client falls
    back to TCP and is checked there. Anything else goes out as it came,
    and is logged with the machine and the hostname.
  - Dropped, also falling back to TCP: other QUIC versions, Initials that
    don't decrypt or carry frames an Initial can't, CRYPTO data that
    contradicts itself, a ClientHello not whole within 2 s, and a machine's
    flows past 4,096 at once.
  - Later Initials to the server's connection ID still use the first one's
    keys, so the proxy keeps each flow by client, server and that first ID,
    for 5 minutes after its last Initial. An Initial that matches no flow
    and doesn't decrypt as a new one is dropped.
  - The unit has `CAP_NET_ADMIN` and netlink for the queue. If the proxy
    isn't reading it, the kernel drops the queued packets: QUIC handshakes
    fail and clients use TCP.
- **Logging:** every passed connection is logged with the machine, the
  hostname, the destination, the bytes each way and the duration, and
  every QUIC handshake with the machine and the hostname. That is the
  per-machine hostname log of phase 1.
- **Refusals in the UI:** a malware download refused, a malware version
  left out of metadata, and a request refused because OSV couldn't be
  reached are also sent to the host agent, a JSON line each on its socket
  (`/var/lib/anastro-hostagent/egress-report.sock`, root's alone;
  `crates/egress/src/report.rs`), at most once per machine, package,
  version and reason in 10 minutes. The host agent passes each to `apid`
  (`POST /v1/agent/machines/{id}/package-refusals`, from the machine's own
  host only), which keeps it as the machine's `machine.package_refused`
  event. `GET /v1/machines/{id}/package-refusals` lists them for the
  machine's viewers, and the machine panel's **Package firewall** section
  shows the latest. Cooldown left-outs aren't sent: they're routine. Best
  effort: up to 1,000 are held while the host agent or `apid` is away, and
  the proxy's log has every one.
- **Limits:** 4,096 open connections per machine. `LimitNOFILE` is 1M.

The registry hosts are fixed in code, not configured:

| Host | Ecosystem |
|---|---|
| `registry.npmjs.org`, `registry.npmjs.com`, `registry.yarnpkg.com` | npm (Yarn classic's default included) |
| `pypi.org` | PyPI index |
| `files.pythonhosted.org` | PyPI files |
| `index.crates.io` | crates.io's sparse index |
| `static.crates.io` | crates.io downloads |
| `proxy.golang.org` | Go's module proxy |
| `rubygems.org`, `index.rubygems.org` | RubyGems (compact index and gems) |
| `repo.maven.apache.org`, `repo1.maven.org` | Maven Central (`/maven2/`) |

## 3. The machine's CA

- Each machine has its own CA (ECDSA P-384 with SHA-384), made by the host
  agent the first time the machine boots with the firewall on. The proxy's
  leaf key is P-384 too. It is kept in the
  machine's record (`Record.egress_ca`) and carried in a live move's `Hello`,
  so the target's proxy goes on with the same one.
- The CA is **name-constrained** to the registry hosts. It can't vouch
  for any other name, even to the machine that trusts it.
- **A registry added later:** a CA made before it can't vouch for it. The
  proxy reads each CA's constraints and passes those hosts through
  unchecked for that machine (logged `unchecked: the machine's CA predates
  this registry`). The host agent gives the machine a new CA the next time
  it boots (not on a live move), and from then on it's checked. A P-256 CA,
  from before CAs were P-384, is replaced at the next boot the same way.
- A machine trusts only its own CA. Since a CA can only fool the one machine
  that trusts it, its key reaching the guest would be no worse than the root
  the guest already has.
- **To the guest:** the host agent puts the certificate (base64 DER, about
  700 characters) on the kernel command line as `anastro.ca=`. The guest's
  init (`crates/guest/src/init.rs`) writes the image's CA bundle with it
  appended to `/etc/ssl/certs/ca-certificates.crt`, replacing the link to
  the image's bundle. Without `anastro.ca` it puts the link back.
- **Who reads that bundle:**
  - `SSL_CERT_FILE` already pointed there: OpenSSL, curl, uv, pip, Go and
    Cargo.
  - The guest agent now also sets `NODE_EXTRA_CA_CERTS` (Node and Bun) and
    `REQUESTS_CA_BUNDLE` (requests, Poetry) to it.
- **Which machines are checked:** a VM is checked only if it was booted
  trusting its CA (`Record.egress_trusted`). Machines already running when
  the firewall comes on, or restored from a save made without it, pass
  through until their next boot, rather than failing TLS.
- **Telling the proxy:** the host agent writes the list of machines (ID,
  address, CA) to `/var/lib/anastro-hostagent/egress.json` (root-only)
  whenever its taps change. The proxy reloads it when it changes, and before
  refusing an address it doesn't know.
- **No opting out:** a machine can't turn the firewall off for itself,
  whatever its env says. The cluster's `enabled` is the only switch.

## 4. Checks

### 4.1 Malware (OSV)

For a package, the proxy sends one `POST https://api.osv.dev/v1/query` with
`{package: {name, ecosystem}}` and no version, following `next_page_token`,
and gets every OSV record for it. A record marks malware if it isn't
withdrawn and any of these hold:

- its `id` starts with `MAL-`, the OpenSSF malicious-packages records;
- one of its `aliases` starts with `MAL-`;
- `database_specific.cwe_ids` contains `CWE-506` (embedded malicious code).
  GitHub's older malware advisories exist in OSV only as `GHSA-` records
  tagged that way. `crossenv`, for one, is `GHSA-c2m4-w5hm-vqjw` with no
  `MAL-` record.

Which versions it marks:

- the versions in its `affected[].versions`;
- every version, if its only range event is `introduced: "0"`;
- for any other range, OSV decides: the proxy asks with `/v1/querybatch`
  for the versions in question and caches the answers.

Other rules:

- PyPI names are normalized as PEP 503 specifies.
- Results are cached in memory, LRU, 50,000 packages, for 5 minutes, clean
  results included. Concurrent lookups of a package share one call.
- OSV calls time out after 10 s. If OSV can't be reached:
  - `fail_open = false` (the default): `503`, naming the package and saying
    OSV couldn't be reached;
  - `fail_open = true`: allowed, with a warning naming the package.
- Records that aren't malware aren't acted on. A download of a version with
  any is logged with their IDs.

### 4.2 Cooldown

- A version is left out of metadata if it was published less than
  `cooldown` ago:
  - npm: by `time[version]`;
  - PyPI: by the earliest `upload-time` of its files;
  - crates.io: by the index entry's `pubtime`;
  - Go: by `/@v/{version}.info`'s `Time`;
  - RubyGems: by the compact index's `created_at`;
  - Maven: by the version's POM's `Last-Modified`.
- Names in `cooldown_exempt` aren't held back; a trailing `*` matches any
  rest.
- The cooldown applies to metadata only, never to downloads. A lockfile that
  already pins a new version still installs it.
- An upstream that answers PyPI's index in HTML only has no upload times. For
  such a package the cooldown is skipped, and that is logged.

### 4.3 npm

- **Package metadata** (`GET /{name}`, `/@scope%2f{name}`, `/@scope/{name}`):
  1. The full document is fetched, even when the client asked for the
     abbreviated form. The abbreviated form has no `time`, which the
     cooldown needs. With no cooldown for the package, the abbreviated form
     is fetched as asked.
  2. Malware versions and versions under the cooldown are removed.
  3. A dist-tag that pointed at a removed version is dropped, except
     `latest`, which moves to the highest release below the removed one.
     With no versions left, the answer is `404` with the reasons.
  4. Tarball URLs under the npm upstream are rewritten to
     `https://<the host asked>/`, so downloads come back through the
     firewall.
  5. The document is trimmed back to the abbreviated form if that was asked
     for.
  6. `cache-control` is passed on. `etag` and `last-modified` are not: a
     filtered document isn't the upstream's.
- **Tarballs** (`/{name}/-/{file}.tgz`): malware gets `403` with
  `{"error": "<name>@<version> is malware (<ids>); the package firewall
  refused it"}`, which npm prints. Anything else is streamed from upstream.
- **Everything else** (`/-/npm/v1/security/*`, search, `npm publish`) is
  passed to the upstream unchanged.

### 4.4 PyPI

- **Project index** (`GET pypi.org/simple/{project}/`):
  1. Fetched from the upstream as PEP 691 JSON, or as HTML if that's all it
     serves.
  2. Each file's version comes from its filename: for wheels and eggs, the
     second `-` field; for sdists, what follows the last `-`.
  3. Files of malware versions and of versions under the cooldown are
     removed, and so are those versions in `versions`.
  4. File URLs are resolved, and those under `pypi_files` are rewritten to
     `https://files.pythonhosted.org/`.
  5. The answer is JSON if the client accepts it, otherwise PEP 503 HTML
     with the hashes, `data-requires-python`, `data-yanked` and the
     core-metadata attributes.
- **Files** (`GET files.pythonhosted.org/...`, PEP 658 `.metadata`
  included): malware gets `403` with a text body. Anything else is streamed
  from `pypi_files`.
- **Other `pypi.org` paths** (the JSON API, `/simple/`): passed to
  `pypi.org`, or to the upstream index for `/simple/`. They aren't filtered.

### 4.5 crates.io

- **Index files** (`index.crates.io/{prefix}/{name}`, JSON lines):
  malware versions are removed. Versions under the cooldown are marked
  `"yanked": true` instead: a new resolution skips them as if they were
  gone, but a `Cargo.lock` that already has one still builds. An index file
  the firewall didn't change is passed on as it came, with its ETag.
- **Downloads** (`static.crates.io/crates/{name}/{name}-{version}.crate`):
  malware gets `403` with a text body. `config.json` is passed on: its
  `dl` is already `static.crates.io`.
- The git index on GitHub isn't checked; Cargo uses the sparse index by
  default since 1.70. Downloads are checked either way.

### 4.6 Go

- **`/{module}/@v/list`:** malware versions are removed. For the cooldown,
  the newest versions' `.info` documents are fetched (up to 20, newest
  first, until one is older than the cooldown) and those inside it removed.
  `.info` times are cached.
- **`/@v/{version}.info`, `.mod`, `.zip`:** malware gets `403`.
- **`/@latest`** (asked for when a module has no tagged release): `403` if
  it's malware or inside the cooldown.
- **Never `404` or `410`:** with the default
  `GOPROXY=https://proxy.golang.org,direct`, those make Go fetch the module
  from its repository, around the firewall. A `403` stops it.
- Module paths are case-decoded (`!x`) for OSV, and versions passed to OSV
  without the `v`.
- `sum.golang.org` isn't touched: checksums are of the real modules.

### 4.7 RubyGems

- **`/info/{gem}`** (the compact index Bundler reads, on either host):
  lines of malware versions and of versions under the cooldown are
  removed, every platform's. The changed file no longer matches the
  checksum `/versions` gives for it, so Bundler fetches it whole each time;
  its `ETag`, `Digest` and `Repr-Digest` are dropped. A file that isn't
  changed is passed on as it came, ranges and all.
- **Downloads** (`/gems/{name}-{version}[-{platform}].gem`): malware gets
  `403`. The name is what comes before the first `-` followed by a version
  (a digit, then digits, letters and dots, with a dot).
- `/versions`, the dependency API and `/quick/` are passed on unchecked.

### 4.8 Maven Central

- **`{group}/{artifact}/maven-metadata.xml`:** malware versions and those
  under the cooldown are removed from `<versions>`, and `<latest>` and
  `<release>` move to the last left. The cooldown looks at the newest
  versions' POMs (up to 20, newest first) for their `Last-Modified`.
- **Its checksums** (`.sha1`, `.sha256`, `.sha512`) are of the filtered
  document. `.md5` of a filtered one is `404`: Maven and Gradle use the
  others.
- **A version's files** (`{group}/{artifact}/{version}/{artifact}-{version}*`):
  malware gets `403`, the POM included, so resolution stops there.
- OSV names are `{group}:{artifact}`. Paths outside `/maven2/` are passed
  on.

### 4.9 Upstream requests

- The request headers are passed on, except hop-by-hop headers, `host` and
  `cookie`. That includes `authorization`, so a private package's token
  reaches the upstream it was meant for. When fetching to filter,
  `if-none-match`, `if-modified-since` and `range` are dropped.
- `set-cookie` is removed from answers.
- A path with a `.` or `..` segment, a backslash or a NUL (decoded or not)
  gets `400`.
- The upstream is reached by its name, with the host's DNS and the host's
  trust roots. Whatever address the machine dialed is ignored.
- Metadata documents over 256 MiB get `502`. Downloads stream with no
  limit.

## 5. Configuration

```toml
[machines.package_firewall]
enabled = true              # default
cooldown = "1d"             # "0s": no cooldown
cooldown_exempt = []        # "@myorg/*", "requests"
fail_open = false           # OSV unreachable: 503 (false) or allow and log (true)

[machines.package_firewall.upstream]   # defaults: the public registries
npm = "https://registry.npmjs.org/"
pypi = "https://pypi.org/simple/"
pypi_files = "https://files.pythonhosted.org/"
crates_index = "https://index.crates.io/"
crates = "https://static.crates.io/"
go = "https://proxy.golang.org/"
rubygems = "https://rubygems.org/"
maven = "https://repo.maven.apache.org/maven2/"
```

- Validation (`crates/config/src/validate.rs`) checks that `cooldown` is a
  duration, that the upstreams are http(s) URLs ending in `/`, and that
  `cooldown_exempt` entries are names or prefixes ending in `*`.
- `machined` (`crates/api/src/node/services.rs`) starts `anastro-egress`
  before the host agent, renders `/run/anastro/egress.env`, and sets
  `ANASTRO_PACKAGE_FIREWALL=true` in `hostagent.env`. It does all three only
  if the image has the unit, so an image without it keeps machines on plain
  NAT.

| Setting | Env var (egress) |
|---|---|
| `cooldown` | `ANASTRO_PACKAGE_COOLDOWN` |
| `cooldown_exempt` | `ANASTRO_PACKAGE_COOLDOWN_EXEMPT` |
| `fail_open` | `ANASTRO_PACKAGE_FAIL_OPEN` |
| `upstream.npm` | `ANASTRO_NPM_UPSTREAM` |
| `upstream.pypi` | `ANASTRO_PYPI_UPSTREAM` |
| `upstream.pypi_files` | `ANASTRO_PYPI_FILES_UPSTREAM` |
| `upstream.crates_index` | `ANASTRO_CRATES_INDEX_UPSTREAM` |
| `upstream.crates` | `ANASTRO_CRATES_UPSTREAM` |
| `upstream.go` | `ANASTRO_GO_UPSTREAM` |
| `upstream.rubygems` | `ANASTRO_RUBYGEMS_UPSTREAM` |
| `upstream.maven` | `ANASTRO_MAVEN_UPSTREAM` |

Vendor credentials for an upstream aren't supported yet (§10).

### Turning it off

- **Cluster:** `enabled = false`. `machined` stops rendering `egress.env` and
  drops `ANASTRO_PACKAGE_FIREWALL` from `hostagent.env`, so the host agent
  restarts and rewrites `table inet anastro-machines` without the redirect:
  plain NAT, nothing decrypted or logged. `machined` doesn't stop units that
  leave the plan, so `anastro-egress` stays up, unused, until the node
  reboots. Machines booted while it was off have `egress_trusted = false`
  and pass through after it's turned back on, until their next boot.
- There's no switch for one machine or project: a machine's env can't turn
  it off, and neither can anyone without the cluster config.
- There's no switch for the hostname log alone.

User-facing docs: `sites/docs/src/content/docs/operate/package-firewall.md`.

## 6. What can break

- **Anything with its own CA bundle, on the registry hosts only.** Docker
  containers inside a machine (`RUN npm install` in a Dockerfile) and Nix's
  `fetchurl`, which uses the bundle shipped in nixpkgs, fail with certificate
  errors on those hosts. The fix is adding
  `/etc/ssl/certs/ca-certificates.crt` to the container.
- **QUIC to the registries** is dropped; clients fall back to TCP. One that
  only speaks QUIC can't reach them.
- **Restarts:** a restart of `anastro-egress` (a deploy) resets the machines'
  open TCP web connections, and QUIC handshakes in progress fall back to
  TCP. Open QUIC connections carry on. A host agent restart doesn't touch
  either.
- **Confusing errors:** a `403` that appears to come from the registry. The
  body says the package firewall refused the package and why.
- **Bundler refetches filtered `/info` files** on every install, since they
  no longer match `/versions`' checksums.
- **Other Maven repositories** (Google's, the Gradle plugin portal, JitPack)
  and other Go proxies (`GOPROXY=goproxy.io`) aren't checked.

## 7. Phases

1. **Redirect and pass through. Built.** The proxy as its own unit, the
   redirect rules, reading QUIC's handshake from a netfilter queue,
   refusing Encrypted Client Hello, and per-machine hostname logging.
2. **Decrypt and check the registry hosts. Built.** The per-machine CA and
   its delivery to the guest, the malware check, the cooldown, vendor
   upstreams.
3. **macOS workers. Not done.** Tart machines use Softnet: there is no
   nftables, so the redirect would be a pf `rdr` on the vmnet bridge, with
   the original destination from pf (`DIOCNATLOOK`). None of that has been
   checked against Softnet yet. Until then macOS machines are unchecked and
   reach the registries directly.
4. **More ecosystems. Built.** crates.io, Go, RubyGems and Maven Central
   (§4.5 to §4.8).
5. **Allowlists. Not done.** Per-machine or per-project egress allowlists on
   top of phase 1's hostname log.

## 8. Testing

- **Unit tests** (`crates/egress`):
  - ClientHello parsing (records split, no SNI, not TLS) and the HTTP Host;
  - the CA: leaves chain to their own machine's CA only, and only for the
    constrained names;
  - the OSV rules (`MAL-` ID, `MAL-` alias, CWE-506, withdrawn, other
    packages, whole-package ranges);
  - npm paths, filtering, the `latest` move, tarball rewriting and the
    abbreviated trim;
  - PyPI names, file versions, filtering, URL rewriting, HTML both ways;
  - crates.io index paths, download names, yanking and removal; Go path
    decoding, version order and `.info` times; RubyGems download names and
    `/info` filtering; Maven paths, metadata filtering and checksums;
  - a CA from before a registry was added isn't current, and says which
    names it covers;
  - QUIC: RFC 9001's and RFC 9369's client Initials, a ClientHello over
    several Initials in any order, later Initials to the server's ID, and
    what's dropped (other versions, bad decryption, contradicting data,
    the hold timeout, the per-machine limit).
- **Refusal reports:** the proxy's lines on the socket, sent once in 10
  minutes (`crates/egress/src/report.rs`); the host agent passing them on,
  retrying when `apid` fails (`crates/hostagent/src/refusals.rs`); `apid`
  taking them only from the machine's host, and listing them for its
  viewers (`crates/api/tests/integrations.rs`); the machine panel's section
  (`web/src/components/inspector.test.tsx`).
- **Firewall tests** against a fake registry and a fake OSV on loopback
  (`crates/egress/src/firewall/tests.rs`): metadata filtering, cooldown
  exemptions, refusals, both `fail_open` settings, PyPI JSON and HTML, and
  each of crates.io, Go, RubyGems and Maven's metadata and downloads.
- **Rules** (`crates/hostagent/src/net.rs`): the redirect, the accept for
  redirected connections, the QUIC queue.
- **On Linux** (`crates/hostagent/tests/egress.rs`, run with
  `nix/kvm-e2e/linux-test.sh -p anastro-hostagent --test egress`): a machine
  network namespace and an internet namespace behind the host agent's real
  nftables rules and the real proxy. It checks:
  - registry traffic is decrypted with the machine's CA and filtered;
  - malware tarballs get `403`;
  - other HTTPS and plain HTTP reach their real destination untouched;
  - QUIC Initials for another host reach it, after the handshake is
    read; those for a registry don't;
  - a machine booted before the firewall passes through;
  - an unknown address is refused.
- **Config** (`crates/config/tests/examples.rs`) and `machined`'s plan
  (`crates/api/src/node/services.rs`).
- **Still to do on the KVM cluster:**
  - a real `npm install`, `uv add`, `pip install`, `cargo build`, `go mod
    download`, `bundle install` and `mvn`/`gradle` build in a machine;
  - a machine with a CA from before the new registries: unchecked until it
    restarts, then checked;
  - a live move with the firewall on, and a reboot restore;
  - the proxy's cost: added latency per connection, and CPU and memory
    under a large install;
  - restarting `anastro-egress`: spliced connections drop, so check that
    clients retry and that new connections work once it's back;
  - a real HTTP/3 client (`curl --http3`, Chrome) in a machine, to a site
    and to a registry, with `nfnetlink_queue` loaded and the unit's
    sandbox in place.

## 9. Later

- **macOS** (phase 3) and **allowlists** (phase 5), above.
- **More registries:** Google's Maven, the Gradle plugin portal, NuGet,
  Packagist, Hex.
- **Datadog's malicious-software-packages dataset** (Apache-2.0) as a second
  feed alongside OSV.
- **The PyPI JSON API** (`/pypi/{project}/json`, which Poetry reads) and
  npm's per-version documents, filtered as the index is.
- **Refusals in a thread's activity**, so the agent working in the machine
  is told as well as the people watching it.
- **Upstream credentials:** a secret reference for a vendor token.

## 10. Open questions

1. **Cooldown default:** `1d` (as built) or `2d` (Aikido Safe Chain's)?
