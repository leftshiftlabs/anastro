# Package firewall

Status: proposed. Nothing here is built yet.

Machines install packages from the public registries over their own NAT
(§11, `crates/hostagent/src/net.rs`), and nothing checks what they fetch. An
agent that runs `npm install` or `uv add` can pull a typosquat or a hijacked
release as easily as a person can, and more often, since it acts on names it
read somewhere. This adds a registry route to the host agent's gateway that
leaves out versions known to be malware and versions too new to have been
looked at. A cluster can put a commercial or self-hosted firewall behind it.

## 1. Goals and non-goals

### Goals

- Every machine's npm and PyPI installs go through a check by default, with
  nothing to configure and nothing to pay for.
- Versions OSV reports as malware are refused, by metadata and by download.
- Versions published less than a cooldown ago are hidden, so installs pick
  the previous release. Most hijacked releases are caught and pulled within
  hours.
- A cluster can name its own upstream per ecosystem (Socket, Endor, Veracode,
  JFrog, Nexus, a self-hosted pkggate), and the gateway forwards to it. The
  cluster doesn't depend on any vendor.
- Linux (Cloud Hypervisor) and macOS (Tart) machines behave the same.

### Non-goals (this version)

- **Enforcement.** Machines keep direct internet access, so
  `npm install --registry https://registry.npmjs.org` still reaches npm
  directly. This changes what installs use by default; it is not a wall.
  Closing that gap is the egress gateway (§21), handled separately.
- Ecosystems beyond npm and PyPI. Cargo, Go, RubyGems and Maven come later
  (§10).
- Detecting malware nobody has reported yet. That is what vendor upstreams
  sell. The cooldown narrows the gap; it doesn't close it.
- Blocking vulnerable (as opposed to malicious) versions. Those are logged
  only.
- Publishing through the gateway.

## 2. Where it runs

The check runs in the **host agent**, on the gateway every machine already
has:

```
process in machine ──HTTP──▶ guest agent 127.0.0.1:7446 ──vsock──▶ host agent gateway
                                                                     │
                                       /v1/inference/, /v1/git/ ─────┼──▶ apid (unchanged)
                                       /v1/registry/npm/ ────────────┼──▶ npm upstream
                                       /v1/registry/pypi/ ───────────┴──▶ PyPI upstream
                                                    (checks against api.osv.dev)
```

It runs in the host agent and not in `apid` for two reasons:

- **Bandwidth.** Package downloads are large (a CUDA torch wheel is close to
  1 GB). They go from the node's own internet link to the machine, never
  through the control plane over iroh.
- **One path for both platforms.** The gateway already serves Linux machines
  over vsock and macOS machines over SSH reverse forwarding
  (`crates/guest/src/gateway.rs`).

The registry routes need no machine token and reach nothing of the control
plane. They are open to every machine, whether or not its project uses the
inference gateway.

## 3. Configuration

```toml
# anastro.toml
[machines.package_firewall]
enabled = true              # default true
cooldown = "1d"             # versions newer than this are hidden; "0s" turns it off
cooldown_exempt = []        # names exempt from the cooldown: "@myorg/*", "requests"
fail_closed = false         # OSV unreachable: false = allow and log, true = refuse (503)

# Optional. Defaults are the public registries.
[machines.package_firewall.upstream]
npm = "https://registry.npmjs.org/"
pypi = "https://pypi.org/simple/"
pypi_files = "https://files.pythonhosted.org/"
```

- Upstreams are set per ecosystem, because every vendor lays out its paths
  differently. Socket uses `/npm/` and `/pypi/simple`, Nexus uses
  `/repository/npm-proxy/`.
- Each URL is `https` (or `http` for a firewall on the node's own network)
  and ends in `/`. Validation (`crates/config/src/validate.rs`) rejects
  anything else, and checks that `cooldown` parses as a duration.
- Our own checks keep running in front of a vendor upstream, as a second
  layer.
- The config reaches each worker's host agent the way `[machines.nix]` does:
  `crates/api/src/node/services.rs` writes it into `hostagent.env`, and
  `crates/hostagent/src/lib.rs` reads it as arguments:

  | Setting | Env var |
  |---|---|
  | `enabled` | `ANASTRO_PACKAGE_FIREWALL` |
  | `cooldown` | `ANASTRO_PACKAGE_COOLDOWN` |
  | `cooldown_exempt` | `ANASTRO_PACKAGE_COOLDOWN_EXEMPT` |
  | `fail_closed` | `ANASTRO_PACKAGE_FAIL_CLOSED` |
  | `upstream.npm` | `ANASTRO_NPM_UPSTREAM` |
  | `upstream.pypi` | `ANASTRO_PYPI_UPSTREAM` |
  | `upstream.pypi_files` | `ANASTRO_PYPI_FILES_UPSTREAM` |

  macOS workers take the same arguments.
- Vendor credentials (an upstream token) are not in this version. An
  upstream that needs them goes in front as a node-local service, or waits
  for §10.

## 4. The guest

When the firewall is enabled, the host agent adds these to every process's
environment:

| Variable | Value | Read by |
|---|---|---|
| `NPM_CONFIG_REGISTRY` | `http://127.0.0.1:7446/v1/registry/npm/` | npm, pnpm, bun |
| `YARN_NPM_REGISTRY_SERVER` | the same | Yarn 2+ |
| `YARN_UNSAFE_HTTP_WHITELIST` | `127.0.0.1` | Yarn 2+, which otherwise refuses plain-HTTP registries |
| `UV_DEFAULT_INDEX` | `http://127.0.0.1:7446/v1/registry/pypi/simple/` | uv |
| `PIP_INDEX_URL` | the same | pip, which already treats `127.0.0.0/8` as secure |

They go in under the machine's own env (`environment()` in
`crates/hostagent/src/host_api.rs`): `MachineSpec.env` and the project's
secrets override them, so a project with a private registry keeps it. A
scoped registry in `.npmrc` (`@org:registry=...`) bypasses the gateway for
that scope, as intended.

The traffic is plain HTTP over the guest's loopback to our own gateway, so no
CA is installed and nothing is intercepted. The guest image (`rootfs.nix`)
doesn't change.

## 5. Malware check

### 5.1 What counts

For a package, the host agent sends one `POST https://api.osv.dev/v1/query`
with `{package: {name, ecosystem}}` and no version, and gets every OSV record
for it. A record marks malware if it isn't `withdrawn` and any of these hold:

- its `id` starts with `MAL-`, the OpenSSF malicious-packages records;
- one of its `aliases` starts with `MAL-`;
- `database_specific.cwe_ids` contains `CWE-506` (embedded malicious code).

The CWE-506 rule is needed. GitHub's older malware advisories exist in OSV
only as `GHSA-` records tagged that way. `crossenv`, for one, is
`GHSA-c2m4-w5hm-vqjw` with no `MAL-` record.

### 5.2 Which versions

- **Explicit versions:** most `MAL-` records list exact versions in
  `affected[].versions`. Those versions are malware.
- **The whole package:** a malware record whose only range event is
  `introduced: "0"` marks every version.
- **Any other range:** the host agent asks OSV which of the versions in
  question match, with `POST /v1/querybatch` (up to 1,000 queries per call),
  and flags those whose results include one of the malware IDs. OSV evaluates
  semver and PEP 440 so we don't have to.

### 5.3 Names

- npm names are used as-is.
- PyPI names are normalized as PEP 503 specifies: lowercase, with runs of
  `-`, `_` and `.` turned into `-`.

### 5.4 Cache

- Results are kept in memory, per host agent, by `(ecosystem, name)`, for 5
  minutes, clean results included. That puts a newly reported version at most
  5 minutes from being refused.
- The cache is bounded (LRU, about 50,000 packages) and lost on restart.

### 5.5 When OSV can't be reached

- `fail_closed = false` (the default): the request is allowed, and a warning
  is logged with the package.
- `fail_closed = true`: the request is refused with `503`, and the detail says
  OSV couldn't be reached.
- Timeout: 10 s per call. Concurrent lookups of the same package share one
  call.

### 5.6 Vulnerabilities

Records that aren't malware aren't acted on. The host agent logs, at `info`,
each version it serves that has one, with the IDs. That's the log half of
what scfw does; there's no prompt to answer.

## 6. Cooldown

- A version is hidden from metadata if it was published less than `cooldown`
  ago:
  - npm: by the document's `time[version]`;
  - PyPI: by the earliest `upload-time` of its files.
- A name matching `cooldown_exempt` isn't held back. A trailing `*` matches
  any suffix.
- The cooldown applies to metadata only, not to direct downloads. A lockfile
  that already pins a new version still installs it, since it was resolved
  before.
- With no publish time to go by (an HTML-only upstream, §7.2), the cooldown
  is skipped for that package, and that is logged.

## 7. Ecosystems

Each route accepts `GET` and `HEAD`, plus `POST` where noted. Anything else
gets `405`.

### 7.1 npm: `/v1/registry/npm/`

**Package metadata**: `GET /{name}`, `/@scope%2f{name}` or `/@scope/{name}`.

1. Fetch the **full** document from upstream (`Accept: application/json`).
   The abbreviated form npm usually asks for
   (`application/vnd.npm.install-v1+json`) has no `time`, so the cooldown
   can't work from it. The full form is about twice the size (TypeScript is
   16 MB against 8.8 MB). That cost falls on the node's link, not the guest's.
2. Remove malware versions and versions under cooldown from `versions` and
   `time`.
3. Fix up `dist-tags`. A tag that points at a removed version is dropped,
   except `latest`, which moves to the most recently published remaining
   version without a prerelease part. With no versions left, the response is
   `404` and names the reason.
4. Rewrite each `versions[*].dist.tarball` that starts with the npm upstream
   to the gateway's own URL. A tarball elsewhere is left as it is.
5. If the client asked for the abbreviated form, trim back to it:
   - top level: `name`, `dist-tags`, `versions`, `modified`;
   - each version: `name`, `version`, `deprecated`, `dependencies`,
     `optionalDependencies`, `devDependencies`, `peerDependencies`,
     `peerDependenciesMeta`, `bundleDependencies`, `bin`, `directories`,
     `dist`, `engines`, `cpu`, `os`, `_hasShrinkwrap`, `hasInstallScript`.
6. Pass `cache-control` through. Don't pass `etag` or `last-modified`, and
   don't forward `if-none-match` or `if-modified-since`: a filtered document
   isn't the upstream's.

**Tarballs**: `GET /{name}/-/{file}.tgz` and `/@scope/{name}/-/{file}.tgz`.

- The version is `file` without `{basename}-` and `.tgz`.
- Check it (§5). Malware gets `403` with
  `{"error": "<name>@<version> is malware (<ids>)"}`.
- Otherwise stream it from upstream, passing `content-length` and
  `content-type` through.
- This catches lockfile installs (`npm ci`), which fetch tarballs without
  asking for metadata. npm rewrites the default registry's host in
  `resolved` to the configured one.

**Everything else** (`/-/npm/v1/security/*` for `npm audit`, `/-/v1/search`):
passed through unchanged, `POST` included. `PUT` and `DELETE` (publish,
unpublish, dist-tag edits) get `405`.

### 7.2 PyPI: `/v1/registry/pypi/`

**Project index**: `GET /simple/{project}/`.

1. Fetch from upstream with
   `Accept: application/vnd.pypi.simple.v1+json` (PEP 691), which gives each
   file's `upload-time` (PEP 700).
2. Take each file's version from its filename:
   - wheels: the second `-`-separated field;
   - sdists (`.tar.gz`, `.zip`): what follows the last `-`.

   Drop files of malware versions and of versions under cooldown, and drop
   those versions from `versions`.
3. Rewrite each file `url` that starts with `pypi_files` (or the index's own
   origin) to `/v1/registry/pypi/files/{rest}`. A URL elsewhere is left as it
   is.
4. Answer in the form the client prefers by its `Accept`: JSON as is, or the
   HTML anchor list rendered from the filtered files, with
   `data-requires-python`, `data-yanked`, `data-dist-info-metadata` and the
   hash fragment.

If the upstream answers with HTML only (Nexus may), the host agent reads the
anchors, applies the malware check, skips the cooldown (§6), and answers the
same way.

**Root index**: `GET /simple/` is passed through.

**Files**: `GET /files/{rest}`, forwarded to `{pypi_files}{rest}`.

- Check the version from the filename (§5). Malware gets `403` with a text
  body.
- Otherwise stream the file.
- PEP 658 `.metadata` files take the same route.

## 8. Security

- **No SSRF.** The host agent fetches only upstream URL plus path. The path
  comes from the machine, so it is rejected (`400`) if any segment is `.` or
  `..`, decoded or not, or if it contains a backslash or a NUL. The node's
  network stays out of reach: a machine can't name a host.
- **Headers.**
  - Forwarded: `accept`, `user-agent`, `npm-command` and `authorization`.
    The last lets a project with its own credentials for a private upstream
    use them. The upstream is the operator's choice.
  - Not forwarded: hop-by-hop headers and cookies.
  - Removed from replies: `set-cookie`.
- **Limits.** A metadata document over 256 MB is passed through unfiltered,
  with a warning. Downloads stream with no size limit.
- **Logging.** Every refusal is logged with the machine ID, ecosystem, name,
  version and reason (`malware: MAL-2025-1234`, `cooldown`, `osv
  unavailable`). Nothing the machine sends is logged beyond the path.

## 9. Testing

- **Unit tests** (`crates/hostagent/src/packages/`):
  - npm metadata filtering, including `latest` moving, dropped tags, the
    abbreviated trim and tarball URL rewriting;
  - tarball file to version, scoped and unscoped;
  - wheel and sdist filename to version, and PEP 503 normalization;
  - the malware rules (`MAL-` ID, `MAL-` alias, CWE-506, withdrawn,
    whole-package ranges);
  - cooldown boundaries and exemptions;
  - path validation.
- **Integration test:** a fake upstream and a fake OSV on local ports serve
  metadata, tarballs and files. The test checks what passes, what is removed,
  each `403`, and both `fail_closed` settings.
- **KVM cluster (by hand, then in the e2e lane):**
  - `npm install` and `uv add` of ordinary packages work;
  - a package with a `MAL-` record is refused, by name and by direct tarball
    URL;
  - a package published today resolves to its previous version;
  - `enabled = false` leaves the guest's env alone.

## 10. Later

- **Cargo:** sparse index plus `config.json` `dl` rewrite. Whether index
  entries carry a publish time for the cooldown is still to be checked; if
  not, it comes from the crates.io API. Source replacement needs a
  `~/.cargo/config.toml` in the image, since cargo can't take it from env.
- **Go:** `GOPROXY` protocol, with the time from `/@v/{version}.info`.
- **RubyGems and Maven.**
- **Datadog's malicious-software-packages dataset** (Apache-2.0) as a second
  feed alongside OSV.
- **Visibility:** refusals in the machine's activity and in the UI, and a
  per-project setting (on, off, a longer cooldown) next to the machine
  defaults.
- **Upstream credentials:** a secret reference for a vendor token.
- **Enforcement:** with the egress gateway, machines lose direct access to
  the registries' hosts, and this becomes the only way in.

## 11. Open questions

1. **Cooldown default:** `1d` (proposed, less in agents' way) or `2d` (Aikido
   Safe Chain's default)?
2. **OSV down:** allow and log (proposed), or refuse?
3. **First version:** is npm and PyPI enough, or should Cargo and Go be in it?
4. **`uv.lock`:** it records direct file URLs. Does `uv sync` keep fetching
   from `files.pythonhosted.org` past the gateway, or re-resolve against
   `UV_DEFAULT_INDEX`? To check on the cluster before this ships. If it
   bypasses the gateway, the lock's sources need handling, which this spec
   doesn't cover yet.
