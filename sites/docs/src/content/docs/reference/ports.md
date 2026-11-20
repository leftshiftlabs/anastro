---
title: Ports and protocols
description: Every port an Anastro node listens on, who may reach it, and the connections it makes out.
sidebar:
  order: 5
---

A reference table of what listens where. For how to lay out the network, see
[Networking](/operate/networking/).

## Open on a node

The image's firewall (nftables) drops inbound traffic except for these.

| Port | Protocol | Reachable from | Service |
| --- | --- | --- | --- |
| 7444 | UDP (QUIC) | Anywhere | The node's iroh endpoint, owned by `machined`. ALPNs `anastro/node/1` (node and maintenance API), `anastro/api/1` (cluster API, passed to `apid`), `dwfs/1` and `dwfs-key/1` (workspace runners), `anastro/agent/1` (host agents), `anastro/unseal/1` (sealed peers). Only enrolled endpoints get past the handshake, except on the last two and in maintenance mode. |
| 7445 | UDP (QUIC) | Anywhere | A worker node's host agent: `anastro/host/1` (commands, terminals and signals from the control plane) and `anastro/migrate/1` (live moves between hosts). |
| 5432 | TCP | `network.private.cidr` | Postgres. |
| 5433 | TCP | `network.private.cidr` | The other major version's Postgres, during an online major upgrade. |
| 8008 | TCP | `network.private.cidr` | Patroni's REST API (health and leader). Changes need a password only `machined` has. |
| 8009 | TCP | `network.private.cidr` | The other major version's Patroni, during an online major upgrade. |
| 2379, 2380 | TCP | `network.private.cidr` | etcd client and peer traffic, for Patroni's leader election only. |
| 3340 | TCP | `network.private.cidr` | `anastrod relay`, plain HTTP, on the node's private address. Only with `iroh.run_relay = true`. |

On a Linux worker, `anastro-egress` also listens on TCP 7449 at the host's address on the machines'
bridge. Machines can't dial it: it only accepts the web connections the host agent redirects to it
([Package firewall](/operate/package-firewall/)).

The private ports are open only on control-plane nodes. A worker-only node opens just the two UDP
ports. Postgres, Patroni and etcd run on control-plane nodes in HA mode; a single-node cluster
runs Postgres alone.

## Loopback and local only

| Address | Service |
| --- | --- |
| `127.0.0.1:7443` TCP | `apid`'s HTTP listener: the cluster API, `/api/docs`, the web UI, and the inference gateway for the local agents sidecar. |
| `127.0.0.1:7445` TCP | The agents sidecar (`anastro-agents`). Only `apid` on the same node calls it. |
| `/run/anastro-secretd/secretd.sock` | `secretd`, the cluster secret store. Root and `apid`'s group only. |

## Inside a machine

| Address | Service |
| --- | --- |
| vsock port 1024 | The guest agent, which the host agent drives: commands, terminals, signals. |
| vsock port 1025 (host side) | Git credentials, served by the host agent to `git-credential-anastro`. |
| vsock port 1026 (host side) | The inference gateway's model endpoints, relayed by the host agent. |
| `127.0.0.1:7446` (guest loopback) | The guest's end of port 1026: `OPENAI_BASE_URL` and `ANTHROPIC_BASE_URL` point here when machine tokens are on. |

## On your computer

| Address | Command |
| --- | --- |
| OS-assigned loopback TCP port | `anastroctl ui` |
| `127.0.0.1:4141` TCP | `anastroctl inference proxy` (change with `--listen`) |

## Outbound connections

| From | To |
| --- | --- |
| Every node | iroh peers and relays, over UDP; the OTLP endpoint, if `observability.otlp_endpoint` is set. |
| `cloudflared`, on control-plane nodes with `[cloudflare] enabled` | Cloudflare's edge (port 7844, and 443), and nothing else but its ingress: the hooks listener on loopback port 7446 and the control-plane relays on port 3340. |
| WAL-G, on the Postgres primary | The backups store. |
| `apid`, `schedd`, `dwfsd` | The workspaces store; the Cloudflare API, to mint R2 temporary credentials for runners. |
| `apid`, `opd` | GitHub, 1Password, model providers, remote MCP servers. |
| Host agents | The Nix caches in `[machines.nix] substituters`. |
| Machines | The internet, through NAT on their host, over TCP and UDP. With the package firewall on, TCP 80 and 443 go through `anastro-egress`, and QUIC handshakes (UDP 443) are read by it on their way out. |
| `anastro-egress`, on Linux workers | Machines' web destinations; the npm, PyPI, crates.io, Go, RubyGems and Maven Central registries (or `[machines.package_firewall.upstream]`); OSV (`api.osv.dev`). |

:::note[Not yet]
WireGuard (UDP 51820) between control-plane nodes isn't built: `[network.wireguard]` is accepted
but ignored.
:::
