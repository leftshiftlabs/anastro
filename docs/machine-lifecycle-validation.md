# Machine lifecycle integration notes

The feature series recovers all three commits through `5c8634cd` from the
cancelled review, plus its pending changes to `crates/api/tests/machines.rs`
and `crates/hostagent/src/mac_upstream.rs`. The original checkout was read
only. Migration 0047 belongs to this feature; 0046 and 0065 through 0069 are preserved.

## Behavior reviewed

- Archive expiry uses the normal destroy transition. Directly created
  machines, retained machines, new attachments, unarchived creator threads,
  and pinned workspace snapshots or fork heads prevent expiry. A database
  trigger locks affected machines while a pin is inserted or updated.
- Project environment and capability defaults apply when fields are omitted.
  Explicit base environments and empty capability lists override them.
  Owners edit defaults; machine retention requires project editor access.
- Workspace services restart after successful and failed exits, with bounded
  backoff. Rebuild hooks finish before commands start.
- Dedicated Linux workers assign pre-bound VFIO devices exclusively, including
  while a failed machine awaits retry. Whole IOMMU groups are required. GPU
  requests need a Nix guest image with drivers. Converged workers, raw USB
  device paths, Tart passthrough, live migration and VM-state saves fail closed
  for unsupported combinations.
- Tart shutdown quiesces the guest and finishes DWFS handover before stopping
  or deleting its VM. Failed checkpoints, handovers and SSH recovery retain
  the clone and machine record for retry. Lost SSH tunnels do not imply that
  the VM stopped. Clone recovery avoids overwriting a disk created before a
  host-agent crash.
- Each VM's proxy restricts workspace, lease, key and snapshot access. Its
  known snapshot history includes a fork's source head and ancestors, rather
  than every snapshot in the same lineage. Peer fetches require a discovered
  provider, this VM's lease token, and the workspace org.
- Privileged guest sockets and the Seatbelt profile live under root-controlled
  `/var/lib/anastro-guest`. A root-owned directory under a user-owned home is
  insufficient because its parent allows replacement.
- The privileged macOS guest agent keeps descriptor-confined file operations,
  but production commands, terminals and browsers fail closed until the guest
  has a backend that can contain every descendant. Standalone test fixtures
  remain the only uncontained exception.

## T3 Code references

Read-only source checkout `/Users/fcjr/git/t3code`, commit
`f7b81e1d1115bc7284b39161d3cd6c7f3184eb1c`. No T3 Code server was run and
`~/.t3/userdata` was not used.

- `packages/shared/src/projectSettings.ts:54` and
  `apps/server/src/serverSettings.test.ts:257` preserve omitted settings and
  explicit overrides. Anastro uses this distinction for machine creation,
  including the sidecar tool, CLI and web form.
- `apps/server/src/storageCleanup.test.ts:2075` covers archived cleanup;
  `storageCleanup.test.ts:2331` rechecks changed owners and new users of a
  checkout during cleanup. Anastro serializes expiry against retention,
  attachment, archive state and pins rather than removing compute from a
  stale candidate list.
- `apps/server/src/project/ProjectSetupScriptRunner.ts:28` exposes completion;
  `ProjectSetupScriptRunner.test.ts:111` exercises observed script completion
  and `:173` cancellation cleanup. Anastro keeps rebuilds before commands and
  supervises long-lived services separately inside the guest.
- T3 Code has no matching Tart, VFIO or DWFS durability implementation. Those
  decisions follow Anastro's scheduler, guest protocol and filesystem design.

## Integration and hardware gates

The storage workstream owns the NFS frontend and peer transport. Its checkout
`/Users/fcjr/.t3/worktrees/anastro/t3-28005c5d` at `93be4290` was inspected
read only. `dwfs-frontends/src/nfs.rs:387` supplies the loopback mount;
`dwfsd/src/peer.rs:139` and `hostagent/src/upstream.rs:96` provide peer routes.
The expected socket is `dwfsd.peer.sock`, with authenticated peer identity
forwarded before HTTP. The Mac VM forwards that socket through its host.

The software entry-point gate is completed by the storage integration.
`anastrod dwfsd` selects FUSE on Linux and loopback NFS on macOS, with the
same control API, forwarded peer socket, checkpoint ordering, lease fences
and upload recovery. The Mac provisioner's existing UID/GID and socket
arguments are accepted. A state-directory lock excludes a second daemon;
private mount intents permit stale NFS recovery only for this runner's mounts.
Unowned exports and failed unmounts fail closed. A registry write failure
after a successful detach cannot prevent the final seal.

The per-VM proxy also scopes transfer-reader leases and provider reports,
and the physical host routes handoffs by org and branch before the catalog
checks the signed source lease and scheduled target. Native daemon-startup
checks use temporary private sockets without mounting a kernel filesystem.
Fake recovery checks cover unknown mounts, failed detach retries, retained
intents and preservation of local files. These close the software gate;
they do not verify kernel NFS or a real Tart boot.

The matching machine invocation was inspected read only at `59473dd5`,
`nix/macos/guest.nix` and `crates/hostagent/src/vm.rs::start_tart`.
After integration on main `7b56dfc8`, 196 combined Rust tests passed, including
45 machine API and 69 host-agent tests. A native `anastrod dwfsd` smoke test
served its API and peer sockets and exited cleanly on SIGTERM without kernel
mounts. See [storage verification](storage-secrets-validation.md) for the
target list, review findings, source references and remaining gates.

Physical Tart boot and Softnet enforcement, kernel NFS/FSEvents behavior,
and physical GPU/USB devices were not available for verification. Contract,
sysfs-fixture and guest-process tests do not substitute for those checks.

## Verification

The series is based on main `efc7b452`, including the RSA/KaTeX security update,
CI security changes, cluster portable-checkpoint removal guard, MCP, Git/PR
and Ghostty terminal work. Only this isolated source checkout was changed.
The Rust checks ran with main `b0ffc556`; the later Ghostty commit changes no
Rust or Bazel sources. Frontend checks and metadata were rerun after that rebase.

Rust tests passed with the shared Bazel cache and a private PostgreSQL 17
instance, 223 tests across these targets:

```text
//crates/api:machines                              41
//crates/api:orgs                                   7
//crates/api:policy                                 8
//crates/config:examples                           17
//crates/guest:agent                                9
//crates/guest:anastro_guest_lib_test                24
//crates/hostagent:anastro_hostagent_lib_test        65
//crates/scheduler:anastro_scheduler_lib_test        16
//crates/anastroctl:anastroctl_bin_test              36
```

The API/CLI targets were rerun after the final rebase and Bazel alias fix.
Main's renamed SHA-2 dev dependency had exposed a missing dev-alias mapping
in `bazel/cargo.bzl`; tests and examples now retain Cargo's dependency names.
The private test database was stopped normally and its data removed after
the tests finished. No main or reference database was started or modified.

- `pnpm --dir web typecheck` passed. The full web run on main `15d6d920`
  passed 570 tests and timed out once in the existing thread-actions test.
  All 67 tests in `src/routes/thread.test.tsx` passed on retry with the
  unchanged 15-second timeout. After rebasing onto `b0ffc556`, the 49 tests
  in `routes/machines`, `components/sidebar`, `components/sidebar-machines`
  and `lib/thread-list` passed, as did typecheck.
  After the final Ghostty rebase, typecheck and the 41 tests in
  `routes/machines`, `components/terminal` and `terminal/metadata` passed.
- `pnpm --dir agents typecheck` and all 121 sidecar tests passed with the
  private database. No database suites were skipped in that run.
- The Linux x86_64 cross-build of `anastro_hostagent` and `anastro_guest`
  passed. This checks compilation, not execution under KVM or physical VFIO.
- Nix parsing passed for the guest environment, Mac provisioner, Mac worker
  and flake. Evaluating Tart with `enableSoftnet = true` resolved the pinned
  `tart-2.37.0` derivation; no Tart package was built or VM booted.
- Formatting and Clippy passed for hostagent, guest, API, the machine API
  tests, config, database, scheduler, CLI and its tests, and anastrod. An
  initial retry hit disk exhaustion; removing this worktree's completed
  private test database recovered space and the retry passed.
- `bazelisk build //crates/xtask` followed by
  `bazel-bin/crates/xtask/xtask codegen --check` from the source root passed.
  Both TypeScript clients were regenerated. `scripts/bazel-sync.sh --check`
  passed with default Bazel isolation and no recorded isolation override.

Logs for this round are `/tmp/anastro-machine-*.log`. Initial guest test
failures from Linux-only foreground reporting and `/tmp` canonicalization
were fixed and rerun. The reference's pending fork-pin and peer-scope
regressions are included. No global cache clean, fresh Cargo target build,
live cluster operation, push, or publication was performed.
