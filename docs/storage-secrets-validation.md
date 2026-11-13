# Storage and secret lifecycle review

Round 3 recovered the four feature/review commits through `93be4290` and the
cancelled review's complete pending binary diff from
`/Users/fcjr/.t3/worktrees/anastro/t3-28005c5d`. That checkout remained read only.
The saved patch and the reference's final diff both hash to
`a524a2f6c651fd9726a7fb4e36954ea846f795b3bad26bc9bfe7de0830c8e1b0`.
Work is isolated in `t3-b5f5fcba`, rebased through main `f6201f42`. Migrations 0046,
0047 and 0065 through 0069 are preserved; storage uses 0055 through 0057.

## Findings and fixes

- Storage lifecycle endpoints require human device credentials before peer
  extraction. API tokens cannot obtain mount grants, take over a writer,
  manipulate user pins or shred an org. Shredding also requires the org owner,
  recent strong authentication and the exact destructive confirmation.
- Writable workstation takeover shares the runner's journal, upload recovery
  and lease fences. An expired source lease is insufficient when its sealed
  head is not Portable. Interrupted workstation writers retain a durable
  recovery guard after their reservation expires. Archive cleanup respects
  that guard and reports only transitions that actually succeeded.
- Unmount and daemon shutdown detach the frontend before the final seal, so
  writes accepted during detach enter the checkpoint. Failed detach retains
  the writer for retry. Parent review also makes daemon shutdown wait and
  retry while any frontend remains attached, so returning from the runner's
  shutdown pass cannot prematurely end that writer. An incomplete upload drain does not release a lease
  as though handover succeeded. Peer handoff stages and fsyncs required data
  before lease release and can inherit blocked source upload duty.
- Snapshot pin insertion takes the GC advisory lock before checking retention,
  preventing collection from racing a successful pin. Root rekey terminates
  when the supplied previous root is already current. A failed secret-consumer
  restart keeps its rollout claim while retrying. Parent review pins that
  claim without expiry before invoking systemd, so a long restart cannot
  overlap another node's reload. The same node can retry and release it.
  A completion receipt also recovers a failed release after the restart
  succeeded, even when the version marker already matches.
- The macOS daemon entrypoint now selects the NFS frontend. Its private API
  and authenticated peer listeners use the same runner as Linux. A process
  lock and durable mount intents fence crash recovery. Per-VM proxies scope
  transfer-reader leases and provider reports; the host routes handoffs by org
  and branch. See [machine integration notes](machine-lifecycle-validation.md).
- Mounting no longer changes global Finder preferences. The NFS server requires
  reserved-port loopback clients. Full ciphertext objects are integrity checked
  before reads; provider selection retains LAN, store and WAN fallbacks.

The recovered implementation also includes user pins in API/CLI/UI, explicit
root rotation and org shredding, rolled-back retention cleanup and durable
pausing of threads whose acting-as user loses access. Pi payloads are inline
PostgreSQL records in this repository; no writer uses a `pd/` object prefix.

## Read-only reference study

T3 Code was inspected at
`f7b81e1d1115bc7284b39161d3cd6c7f3184eb1c` in `/Users/fcjr/git/t3code`.
No T3 Code process was started and `~/.t3/userdata` was not used.

- `apps/server/src/sourceControl/sourceControlHostSecrets.ts:85` resolves
  references, and `:115` invalidates referenced secrets or the whole cache when
  settings cannot be read. Its test at `sourceControlHostSecrets.test.ts:111`
  rereads a rotated secret after invalidation. Anastro uses explicit versions
  and invalidation rather than retaining resolved values indefinitely.
- `apps/server/src/secrets/SecretRequests.ts:125` checks the pending request and
  current run before accepting a value; `:167` records status without the value.
  `SecretRequests.test.ts:366`, `:431` and `:465` cover value-free tracing,
  stopped runs and owner-only files. Anastro rechecks current user/run access,
  persists revocation fences, and excludes values from status and audit data.
- T3 Code has no matching DWFS, peer lease or keyd implementation. Those
  decisions follow Anastro's catalog, scheduler and filesystem contracts.

The machine invocation was inspected at `59473dd5`, including
`nix/macos/guest.nix` and `hostagent/src/vm.rs::start_tart`. Its root-owned
per-VM daemon supplies the configured sockets and sandbox UID/GID directly.

## Verification

Before the machine integration, 386 Rust tests across 21 affected targets and
571 web tests passed. After rebasing onto the combined machine/security main,
196 Rust tests passed across these eight targets:

| Target under `//crates/` | Tests |
| --- | ---: |
| `api:machines` | 45 |
| `api:threads` | 28 |
| `dwfsd:anastro_dwfsd_lib_test` | 5 |
| `dwfsd:runner` | 7 |
| `dwfsd:control_plane` | 2 |
| `hostagent:anastro_hostagent_lib_test` | 69 |
| `guest:anastro_guest_lib_test` | 24 |
| `scheduler:anastro_scheduler_lib_test` | 16 |

The native macOS startup test starts the actual daemon implementation with
temporary private sockets, checks API responses and socket modes, rejects a
second daemon, shuts down and restarts. Fake recovery tests exercise unknown
mounts, failed unmount retries and preservation of local files. The Linux
x86_64 DWFS runner cross-build passes. The native `anastrod` binary builds.
A separate binary smoke test starts `anastrod dwfsd`, reads its mounts API,
checks both private sockets and exits cleanly on SIGTERM without kernel mounts.

Both TypeScript typechecks, all 123 sidecar tests and 69 affected web tests
passed after integration. Formatting and Clippy passed for the changed runtime,
its tests, database, machine API and daemon binary. Clippy also exposed two
small warnings in the merged host-agent test fixtures; those were corrected.
The source-root xtask codegen check, both regenerated TypeScript clients and
`scripts/bazel-sync.sh --check` pass with default Bazel isolation.

Parent review reran 292 Rust tests across the machine and thread APIs,
API library, runner, NFS frontend, host agent, GC, keyd and secretd. An
archive/pin test initially exceeded its two-second bound during a combined
database run; the focused retry and complete 45-test machine suite passed
with that bound unchanged. The added daemon shutdown and reload ownership
regressions, formatting and Clippy checks passed. Final generated-file
checks also passed after rebasing through the workspace-read security fix.
The rebuilt native daemon passed another private-socket startup and SIGTERM
smoke test after the parent shutdown and reload fixes.

The parent PostgreSQL socket became unavailable during verification, so the
final database suites used this checkout's private PostgreSQL 17 instance.
No database suites were skipped. Logs are `/tmp/anastro-storage-round3-*.log`.
The shared Bazel cache was used without a fresh Cargo target or global clean.

Kernel NFS/FSEvents, a real Tart/Softnet boot, physical GPU/USB/KVM and a live
S3 fleet remain unverified hardware/service gates. Contract tests do not replace
those checks. No live cluster, main checkout, reference checkout or account was
modified, and nothing was pushed or published.

If a node permanently disappears during a consumer restart, verify its
systemd restart jobs have ended before releasing its pinned reservation.
On a control-plane node, an operator with root access can send
`DELETE /v1/consumer-rollout` to `/run/anastro-secretd/secretd.sock`, with
the owning node name as a JSON string. Claims acquired before a restart
begins still expire after two minutes.
