---
title: Observability
description: Check a cluster's health, read service logs, see built-in alerts, and export metrics over OTLP.
sidebar:
  order: 13
---

Every node checks itself every 30 seconds and reports what's failing and which alerts are raised.
This page covers reading that with `anastroctl`, service logs, the built-in alerts, and exporting
metrics to your own monitoring. Until a device is signed in, add `--as-operator` to the commands
that use a node's API, such as `node status`, `node services` and `node logs`.

## Check the cluster

```sh
anastroctl node status            # health, version, API health, git revision and alerts
anastroctl node services          # each node's services and their state
```

Each takes `-n <node>`, repeatable, to ask only some nodes. `node status` exits non-zero if
a node isn't healthy.

`node status` uses each node's own API, so it answers with `apid` or Postgres down. A node lists as
failing any service that isn't active, and:

| Check | Failing when |
|---|---|
| `secrets` | The node is sealed: it lacks a secret its config needs (see [secrets](/operate/secrets/)) |
| `starting` | It hasn't started its services yet |
| `etcd-member` | Its etcd member sees no leader (3 or 5 nodes) |
| `postgres-replication` | Its Postgres neither leads nor replicates close behind (3 or 5 nodes) |
| `secure-boot` | `[node.boot] secure_boot` is set but it booted without Secure Boot |
| `image-security` | A production image lacks its signed PCR 11 epoch policy or `/var` is not bound to PCR 7 and PCR 11 |

This is what an [upgrade](/operate/upgrades/) waits for. Alerts are reported beside it but don't
make a node unhealthy.

The API column asks each node's `apid` whether it's up and reaches the database. A dash means
the API could not be reached, including when using an operator key that only the node API admits.

More detail:

```sh
anastroctl cluster postgres status       # members, roles and replication lag
anastroctl cluster backup status         # base backups and WAL archiving
anastroctl cluster etcd members
anastroctl cluster host list            # hosts and what their machines take
anastroctl cluster fs status             # workspace GC
anastroctl node list                 # control-plane nodes registered with the cluster
```

## Logs and restarts

```sh
anastroctl node logs -n cp1 apid                 # the last 100 entries
anastroctl node logs -n cp1 postgres -f          # and follow
anastroctl node logs -n cp1 schedd --lines 1000
anastroctl node restart -n cp1 apid
```

Service names are the ones `anastroctl node services` lists: `apid`, `schedd`, `postgres`, `etcd`,
`relay`, `agents`, `secretd`, `keyd`, `opd`, `hostagent`, `dwfsd`, `egress` (the
[package firewall](/operate/package-firewall/)), and `postgres-other` during a
Postgres major upgrade. In a 3- or 5-node cluster, `postgres` is Patroni.

## Alerts

| Alert | Raised when |
|---|---|
| `BackupsDisabled` | Backups are off |
| `BaseBackupMissed` | No base backup in the store, or the next one is an hour late |
| `WalArchiveStalled` | WAL archiving has failed for 5 minutes |
| `BackupVerifyFailed` | The latest backup verification failed |
| `ReplicationLagHigh` | A replica is over 16 MiB behind |
| `EtcdQuorumAtRisk` | One more etcd member down and etcd loses quorum |
| `PostgresNoPrimary` | No Postgres member leads |
| `KeyProviderUnavailable` | `keyd` lacks its keys or isn't running, with the filesystem on |
| `SecretStoreUnavailable` | `secretd` isn't running on a node with the secret store's key |
| `TunnelDown` | The tunnel is on and this control-plane node's `cloudflared` isn't connected to Cloudflare |
| `TunnelStopped` | The watchdog stopped this node's `cloudflared` because its hooks listener fails `/healthz`; the tunnel's other connectors carry its traffic |

Cluster-wide alerts come from the Postgres primary, which also records each raise and clear as an
event. `anastroctl node status` shows them under each node.

## Export metrics over OTLP

```toml
[observability]
otlp_endpoint = "https://otel.example.com:4318"
otlp_headers  = { authorization = "secret:observability/otlp_token" }
```

```sh
printf 'Bearer %s' "$TOKEN" | anastroctl cluster bundle set observability/otlp_token
anastroctl cluster unseal
anastroctl cluster apply
```

Each node then pushes metrics after every round of checks to `<otlp_endpoint>/v1/metrics`, as OTLP
over HTTP with JSON bodies, with each header's value read from the secret it names. Every collector
and most hosted backends take this. Changes apply live. Worker-only nodes export too.

Resources carry `service.name = "anastro-machined"`, `host.name` and `anastro.node.name` (the node),
`anastro.cluster.name` and `anastro.cluster.id`, and `service.version` (the image version). Metrics
include:

| Metric | Meaning |
|---|---|
| `anastro.node.healthy`, `anastro.node.failing{check}` | What `node status` reports |
| `anastro.node.sealed` | 1 while the node lacks a secret |
| `anastro.alert.active{alert}` | 1 while the alert is raised |
| `anastro.postgres.primary`, `anastro.postgres.replica_lag_bytes` | Which node takes writes, and how far replicas are behind |
| `anastro.backup.wal_archive_age_seconds`, `anastro.backup.base_backup_age_seconds` | Backup freshness |
| `anastro.postgres.database_size_bytes`, `anastro.postgres.xid_headroom`, `anastro.postgres.backends` | Postgres's own statistics, with no exporter to run |

Each alert raised or cleared is also sent as a log record to `<otlp_endpoint>/v1/logs`, as
`anastro.alert.raised` or `anastro.alert.cleared`.

:::note[Not yet]
Traces, iroh connection metrics, and the alerts for certificate expiry and an unreachable store.
:::
