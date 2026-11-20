---
title: Networking
description: How anastroctl and hosts reach nodes over iroh, the relays, who nodes let in, and which ports to open.
sidebar:
  order: 10
---

Everything that manages a cluster, and every host that runs machines, talks to nodes over
[iroh](https://iroh.computer): QUIC connections authenticated by each end's key. Nodes need no
public IP and no inbound port beyond iroh's. This page covers relays, which peers a node admits,
the ports, and reaching the web UI.

## How clients reach a node

Your client file pins each node by its endpoint ID (see
[the client file](/operate/config-repo/#the-client-file)). `anastroctl` dials that ID, trying the
`addrs` you listed directly and the node's relay alongside, and upgrades to a direct path when it
can. Addresses and relay URLs are only hints: the connection succeeds only if the node holds the
pinned key.

Each node has one endpoint, on UDP port 7444, owned by `machined`. It serves the node API itself and
passes the cluster API to `apid`, so the node API keeps working when `apid` or Postgres is down.

## Relays

A relay carries traffic between two endpoints that can't reach each other directly. It sees only
encrypted datagrams.

```toml
# anastro.toml
[iroh]
run_relay = true                        # each control-plane node runs a relay

# nodes/cp1.toml
[node.iroh]
relay_url = "http://10.10.0.11:3340"    # this node's own relay
```

- With `run_relay`, every control-plane node runs a relay on its private address, port 3340, and
  needs `network.private.cidr` and its own `relay_url`. No two nodes may share a relay URL.
- A node's `relay_url` is its fixed home relay, so its address (endpoint ID plus relay) never
  changes and needs no discovery. Put the same URL in the client file's `relay`.
- A worker-only node's `relay_url` is one of the control-plane nodes' relays; its host agent
  reaches every control-plane node through their relays when it can't connect directly.
- Without `run_relay`, a `relay_url` must be listed in `iroh.relays`, for relays you run elsewhere.

Public relays and iroh's public discovery are never used. Relays admit only endpoints the cluster
knows.

## Who a node admits

A node refuses any peer right after the handshake unless it's one of:

| Peer | Admitted because | Gets |
|---|---|---|
| Your operator key | It's in `cluster.operator_keys` of the config the node runs | Admin on the node API; on the cluster API, only listing, cordoning, draining and rebalancing hosts |
| A signed-in device | A user approved its key, or it redeemed a link | What the user's roles allow |
| Another node | It's registered, or named in the node's signed config | Cluster traffic |
| A host agent | It registered, with its node's proof | The agent protocol only |

Postgres holds the list of devices and nodes; every node keeps a copy, so enrolled peers still get
in while Postgres is down. A revoked device is cut off within seconds.

## Ports

The image's firewall drops everything else.

| Port | Protocol | From | For |
|---|---|---|---|
| 7444 | UDP | Anywhere | The node's iroh endpoint: node API, cluster API, peers |
| 7445 | UDP | Anywhere | A host's agent: commands, terminals and live moves of its machines |
| 5432 | TCP | `network.private.cidr` | Postgres |
| 8008 | TCP | `network.private.cidr` | Patroni's API (3 or 5 nodes) |
| 2379, 2380 | TCP | `network.private.cidr` | etcd client and peer (3 or 5 nodes) |
| 5433, 8009 | TCP | `network.private.cidr` | The other Postgres major and its Patroni, during a [major upgrade](/operate/upgrades/#upgrade-postgres-to-a-new-major-version) |
| 3340 | TCP | `network.private.cidr` | The node's relay, with `iroh.run_relay` |

Outbound, nodes reach the backups and workspaces stores, the Cloudflare API (for R2 temporary
credentials), your OTLP endpoint, the Nix caches hosts fetch machine environments from, and the
model providers, GitHub and 1Password.

Keep control-plane nodes on one private network with low latency between them: every commit waits
for a replica.

## Machines' network

The rules below describe Linux machines. Dedicated Mac workers use Tart's isolated Softnet
network; the worker module requires a Softnet-enabled build. Physical enforcement remains a
hardware verification gate. See [Hosts](/operate/hosts/#apple-silicon-macos-workers).

Each machine has its own address, the same on any host, and reaches the internet through NAT on its
host. It can't reach other machines, its host, private and link-local ranges, the host's LAN, or any
network the host routes to other than by its default route.

Its web connections (TCP 80 and 443) go through the host's egress proxy, `anastro-egress`, which
checks npm, PyPI, crates.io, Go, RubyGems and Maven packages and logs every connection's hostname. QUIC (UDP 443) goes out
directly once the proxy has read its hostname, except to the registries, where clients fall back
to TCP. Other TCP and UDP ports go out as they are. See
[Package firewall](/operate/package-firewall/).

## etcd peer certificates

In HA clusters, etcd peers use mutual TLS with per-member identities. Keep certificates in
the encrypted secrets bundle, and renew them before expiry:

```sh
anastroctl cluster bundle renew-etcd
anastroctl cluster unseal
```

Rotate the peer CA in stages so every member trusts the new CA before using it:

```sh
anastroctl cluster bundle etcd-ca prepare
anastroctl cluster unseal
anastroctl cluster bundle etcd-ca activate
anastroctl cluster unseal
anastroctl cluster bundle etcd-ca finish
anastroctl cluster unseal
```

Wait for every node to receive each stage before continuing. Commit the updated `secrets.age`
and retain it with the config repo. Private-network firewall rules still apply to etcd ports.

## The web UI

`anastroctl ui` opens the web UI in your browser, signed in as your device: it forwards the cluster
API over iroh to a port on `localhost`. It needs a device the cluster knows (see
[the first admin](/operate/install-nodes/#the-first-admin)).

Signing in a device (`anastroctl login`, invites, recovery links) and `anastroctl cluster recover`
go over iroh too: the nodes and relays admit a new device's key once someone approves it, a link's
key while the link is live, and the bundle's recovery key, each only for that. Nothing needs an
HTTPS endpoint.

## Cloudflare Tunnel

The tunnel is optional. It gives the cluster public hostnames without a public IP or an inbound
port, for three things only:

- **Relays.** One hostname per control-plane node, such as `relay-1.example.com`. Relays are
  stateful, so they can't share a hostname. Cloudflare sees only encrypted traffic.
- **A hooks hostname**, such as `hooks.example.com`. It carries GitHub's webhooks and redirects
  (see [GitHub](/using/github/)), and the cluster's signed `/.well-known/anastro`, which clients
  use to find the cluster's nodes again when they move.
- Nothing else. The API and the web UI are never on the tunnel; everything else gets a 404.

The tunnel is locally managed: its ingress comes from the cluster's config, not the Cloudflare
dashboard, so nobody with access to the Cloudflare account can point a hostname at a service on
your private network. Each control-plane node runs `cloudflared` as its own user, and the node's
firewall lets it reach only Cloudflare and its own ingress.

To set it up, with `cloudflared` on your workstation:

```sh
cloudflared tunnel login                           # once, for the zone
cloudflared tunnel create anastro                  # prints the tunnel's ID
anastroctl cluster bundle set cloudflare/tunnel_credentials < ~/.cloudflared/<tunnel-id>.json
cloudflared tunnel route dns anastro hooks.example.com
cloudflared tunnel route dns anastro relay-1.example.com   # and one per control-plane node
```

Then turn it on in `anastro.toml`, give each control-plane node its relay hostname, and apply:

```toml
[cloudflare]
enabled        = true
tunnel_id      = "<tunnel-id>"
credentials    = "secret:cloudflare/tunnel_credentials"
hooks_hostname = "hooks.example.com"

[iroh]
run_relay = true
```

```toml
# nodes/cp1.toml
[node.iroh]
relay_url = "https://relay-1.example.com"
```

```sh
anastroctl cluster unseal      # sends the credentials to the nodes
anastroctl cluster apply
```

Cloudflare's free Universal SSL certificate covers names one level under your zone
(`hooks.example.com`), not deeper (`hooks.anastro.example.com`), unless you add a certificate for
that level.

With the tunnel on, `cluster apply` also signs the cluster's `/.well-known/anastro`: its nodes,
relays and operator keys. Sign-in links carry the operator keys, and clients trust a document
only if one of those keys signed it, because Cloudflare ends TLS for the hooks hostname. A new
workstation can add a cluster by name: `anastroctl login hooks.example.com --operator-key <key>`.

:::note[Not yet]
WireGuard between sites (`[network.wireguard]`) and relay-only nodes (`roles = ["relay"]`) aren't
built. The tunnel hasn't been tested against Cloudflare itself yet.
:::

## Next

[Package firewall](/operate/package-firewall/).
