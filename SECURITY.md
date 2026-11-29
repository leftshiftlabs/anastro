# Security policy

## Reporting a vulnerability

Please don't open a public issue for a security problem. Report it privately through
[GitHub's vulnerability reporting](https://github.com/leftshiftlabs/anastro/security/advisories/new)
(the repository's **Security** tab, then **Report a vulnerability**).

Include what you found, the commit or release it affects, and how to reproduce it. We'll
acknowledge the report, keep you posted while we fix it, and credit you in the advisory unless
you'd rather we didn't.

## Supported versions

Anastro is early and has no prebuilt releases. Fixes land on `main`; build from the latest commit
to pick them up.

## Scope

Anything that breaks the guarantees in the
[security model](https://docs.anastro.dev/reference/security/) is in scope. For example:

- a machine reaching another machine, the host, or the control plane beyond its own API;
- secrets or credentials reaching a machine, a log, or a backup unencrypted;
- running a node image or config the cluster's keys didn't sign;
- getting past authorization in `apid` or the Cedar policies.

The keys under `nix/dev/` and the test fixtures are public on purpose, for local dev and test
clusters only. Never enroll them on a real node. Config validation rejects the published test
operator keys.
