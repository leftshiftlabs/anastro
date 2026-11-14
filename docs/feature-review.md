# Feature and documentation review

Reviewed the feature series since the original public documentation through
`65d60c23` on 2026-11-13. This review compares user-facing claims and procedures
with the implementation. It does not replace runtime or hardware acceptance
testing. Existing machine and storage validation reports remain the record of
the feature series' test runs.

## Findings addressed

- The quickstart and node-install guide incorrectly said installed clusters
  could not create their first admin. `crates/anastroctl/src/bootstrap.rs`
  calls the operator-authenticated bootstrap-admin API with the invoking
  device. Existing users prevent reassigning the first-admin identity.
- Installer examples used production outputs without supplying the required
  public signing keys. The guides now separate signed production images from
  explicitly unsigned development outputs and explain the development node's
  Secure Boot setting.
- Machine and environment docs omitted Mac workers, exclusive VFIO devices,
  project defaults, service supervision and archive retention. The limitations
  page still said Mac and device support did not exist.
- Storage docs omitted user snapshot pins, workstation takeover and recovery,
  DWFS root rotation, org key destruction and rollback-history collection.
  They also implied a separate thread-payload object store existed. Payloads
  currently live inline in Postgres.
- Secret-store docs said services could not consume stored secrets. They now
  cover versioned credentials, consumer selection, serialized restart ownership
  and the bootstrap keys that still require the bundle workflow.
- The landing page and docs introduction claimed secrets never reached a
  machine or model. Provider keys stay on the control plane; approved project
  secrets reach machines, and output scrubbing has documented limits.
- Limitations still denied MCP OAuth, worker removal, terminal environment
  secrets and brokered `gh`. The corresponding implementations and restrictions
  are now reflected in the public docs.
- Account recovery instructions granted org owners powers restricted to cluster
  admins. Those instructions now match the authorization rule.
- Native app enrollment, model context handoffs, usage-limit resumption and
  inline visuals were missing from the main feature descriptions.
- The configuration generator marked active settings as unused, including
  archive cleanup, rollback retention and branch-prefix enforcement. It also
  lost manually maintained release-download limits on regeneration. Its
  annotations now preserve active limits, hard caps and node boot guidance.

## Coverage and source checks

| Area | Sources checked | Public documentation |
| --- | --- | --- |
| Threads and models | `agents/src/host.ts`, `handoff.ts`, `html.ts`; cluster thread API; usage-limit UI | Threads, Inference, README, landing page |
| Git and pull requests | Cluster GitHub integration, guest helpers, GitHub UI and feature commits | GitHub guide, limitations, README, landing page |
| MCP authentication and interactions | MCP interaction implementation, current MCP guide, feature commits | Existing MCP guide retained; obsolete limitation removed |
| Machines and defaults | Machine/project CLI, machine API, scheduler, host hooks, worker modules | Machines, Environments, Hosts, limitations |
| Workspace durability | Mount CLI, browse and filesystem APIs, runner and lifecycle validation notes | New workspace-mount guide, Storage, Machines |
| Secrets | Store CLI, `node/store_consumers.rs`, rotation and storage validation notes | Operator Secrets, security model |
| Apps and local authentication | Desktop enrollment and cluster code, pairing UI, phone CLI, local proxy and WebAuthn code | New apps guide, web UI, CLI, security model |
| Cluster administration | Bootstrap implementation, etcd PKI CLI, image and release guidance | Quickstart, Build images, Install nodes, Networking |

## Remaining acceptance gates

The [machine](machine-lifecycle-validation.md) and
[storage](storage-secrets-validation.md) reports distinguish completed native
daemon and contract tests from outstanding physical checks. Real Tart/Softnet
boot, kernel NFS/FSEvents, physical GPU/USB/KVM and live S3-fleet validation
remain acceptance gates. The public docs and landing page preserve those limits.

No live cluster, user account, mounted filesystem or published site was changed
as part of this review.

## Verification for these changes

- Built `//crates/anastroctl` with Bazel and generated the CLI reference from
  that binary. Both reference generators produce identical output on rerun.
- Docs and landing-site type checks and production builds pass. Astro reports
  warnings for its missing optional i18n collection and 404 content entry.
- Checked 3,774 internal page and anchor links across 39 built docs pages with
  no errors.
- Reviewed the landing page in desktop and mobile browser layouts and the
  security page at mobile width. Fixed setup-command overflow; both mobile
  pages now have a document width of 390 pixels in a 390-pixel viewport.
- No runtime code changed. Hardware acceptance suites were not rerun.
