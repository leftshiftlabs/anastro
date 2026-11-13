---
title: API
description: Anastro's HTTP APIs, how to reach them, how they authenticate callers, and how they report errors and stream.
sidebar:
  order: 3
---

Everything the web UI and `anastroctl` do goes through HTTP APIs described by OpenAPI 3.1
documents. This page lists them, how to reach them, and the conventions they share.

## The API documents

The documents are generated from the server code and committed in
[`api/openapi/`](https://github.com/leftshiftlabs/anastro/tree/main/api/openapi). CI fails if
they drift from the code, so the committed files always match what ships.

| Document | API | Served by | Reached over |
| --- | --- | --- | --- |
| `cluster.json` | The cluster API: orgs, projects, machines, threads, filesystems, hosts, inference, integrations, auth, cluster secrets | `apid` on every control-plane node | iroh ALPN `anastro/api/1`, and HTTP |
| `node.json` | The node API: health, services and logs, config, upgrades, Postgres, etcd, backups, storage checks, reset | `machined` on every node | iroh ALPN `anastro/node/1` |
| `maintenance.json` | What a node in maintenance mode serves: its disks and interfaces, and taking a first config | `machined`, while the node has no config | iroh ALPN `anastro/node/1` |
| `dwfs.json` | The workspace filesystem's control API for runners: leases, heads, locations | `apid` | iroh ALPN `dwfs/1` (internal) |
| `agents.json` | The agents sidecar's API, which only `apid` on the same node calls | `anastro-agents` on `127.0.0.1:7445` | Loopback HTTP (internal) |

The cluster API is the one you script against. The node API keeps working while Postgres or
`apid` is down, which is when you need it. `anastroctl node status`, `node services`, `node logs`,
`cluster apply`, `cluster upgrade` and `cluster backup` use it.

Authorization is declared in the documents too: each operation's `x-roles` names the minimum
role it needs, and those compile into the Cedar policies committed in
[`api/policies/`](https://github.com/leftshiftlabs/anastro/tree/main/api/policies). See
[Security](/reference/security/#authorization).

## Browse the API reference

Every `apid` serves an interactive reference (Scalar) at `/api/docs`, and the cluster document
itself at `/api/openapi/cluster.json`. The simplest way to open it is through `anastroctl ui`:

```sh
anastroctl ui
# then open http://localhost:7480/api/docs in the browser it signed in
```

## Transports

| Transport | Who uses it | How it works |
| --- | --- | --- |
| HTTP over iroh | `anastroctl`, `anastroctl ui`, host agents, other nodes | QUIC to the node's UDP port 7444. Each bidirectional stream carries one HTTP/1.1 connection, and the ALPN picks the API. The caller's iroh endpoint ID is its identity. |
| HTTP | Browsers and scripts | `apid` listens on `127.0.0.1:7443`, loopback only, plain HTTP. |

Over iroh, a node owns one endpoint (in `machined`). It serves the node API itself and passes
`anastro/api/1` and `dwfs/1` streams to `apid` over a local socket. Only enrolled peers get in
(nodes, approved devices, registered host agents, and the config's operator keys); anyone else is
refused right after the handshake, before any request is read. The exceptions are a node in
maintenance mode, which serves its maintenance API to anyone, and the protocols host agents
register on and sealed nodes ask their peers for secrets on.

:::note[Not yet]
Cloudflare Tunnel isn't built: the image runs no `cloudflared`, and the `[cloudflare]` config
table is accepted but ignored. So there's no public HTTPS endpoint out of the box. Browsers reach
the API through `anastroctl ui`, which listens on loopback and forwards over iroh as your device,
or through an ingress you put in front of `apid` yourself. `anastroctl login` and
`anastroctl cluster recover` need an HTTPS API (`https_api` in the client file); plain HTTP is allowed
only to `localhost`.
:::

## Authentication

| Credential | Sent as | Used by |
| --- | --- | --- |
| Device key | The iroh connection itself | `anastroctl`, `anastroctl ui`, `anastroctl inference proxy`. Each device has its own key, approved once with `anastroctl login` and `anastroctl account device approve <code>`. |
| Operator key | The iroh connection (`anastroctl --as-operator`) | The keys in `cluster.operator_keys`. On the node API they're admins, with no database needed. On the cluster API they may only list and drain nodes and hosts. |
| Web session | Cookie `anastro_session` (`HttpOnly`, `SameSite=Strict`, and `Secure` except over plain HTTP to loopback) | The web UI. Signed in by a code another device approves, a passkey, an OIDC provider, or Cloudflare Access. Accepted only from the UI's own origin. |
| API token | `Authorization: Bearer anastro_at_…` | Scripts and CI. Made with `anastroctl account token create --ttl <ttl>`, optionally limited to projects (`--project`) and operations (`--scope`, or `read` for every `GET`). At most `[auth] api_token_max_ttl` (90 days by default). |
| Service-account token | `Authorization: Bearer anastro_sat_…` | Automation acting as a service account. `anastroctl org service-account token <name>`, an hour by default, a day at most. |
| Gateway token | `Authorization: Bearer agw1.…` or `x-api-key` | The inference gateway (`/v1/inference/…`) only: thread, machine and personal tokens. |

Tokens are shown once and stored only as hashes. A session lasts `[auth] session_idle` unused
(2 hours) and `[auth] session_max` at most (7 days).

**Sensitive actions** (revealing a secret, approving devices, inviting people, issuing recovery
links, linking inference accounts, deleting projects) need a device key, or a passkey or OIDC
sign-in within `[auth] step_up` (5 minutes). API tokens never qualify. A refusal a fresh sign-in
would lift is a `403` with problem type `urn:anastro:problem:step-up-required`, which the UI turns
into a "Confirm it's you" prompt.

## Errors

Errors are [RFC 9457](https://www.rfc-editor.org/rfc/rfc9457) problem documents with content type
`application/problem+json`:

```json
{
  "type": "about:blank",
  "title": "Forbidden",
  "status": 403,
  "detail": "this needs a passkey or OIDC sign-in in the last 5 min: sign in again to confirm it's you"
}
```

`type` is `about:blank` unless a client should act on it, as with
`urn:anastro:problem:step-up-required`. A resource that doesn't exist is a `404`.

## Streaming

Long-running output streams as Server-Sent Events (`text/event-stream`):

| Endpoint | Streams |
| --- | --- |
| `GET /v1/threads/{id}/events` | A thread's events as they happen |
| `POST /v1/machines/{id}/bash` | A command's output (`output` events, then a `result`), when sent with `Accept: text/event-stream` |
| `POST /v1/inference/responses`, `…/chat/completions`, `…/messages`, `…/anthropic/v1/messages` | Model responses, when the request asks to stream |
| `GET /v1/services/{name}/logs?follow=true` (node API) | A service's journal as it grows |

Terminals are a WebSocket: `GET /v1/machines/{id}/terminal?rows=<rows>&cols=<cols>` upgrades
(`101`) to a login shell in a running machine.

## Raw calls with anastroctl

`anastroctl api get` sends a `GET` to the cluster API over iroh as your device, and prints the
response body:

```sh
anastroctl api get /v1/machines
anastroctl api get /api/openapi/cluster.json -n <node>
```

It asks the first node in the context unless `-n` names one. Only `GET` is supported; for
anything else, use the command for it (see [anastroctl](/reference/cli/)) or an API token over
HTTP.

For the full design, see the spec's
[API definition](https://github.com/leftshiftlabs/anastro/blob/main/docs/spec.md#53-api-definition-openapi-is-the-contract)
and [authentication](https://github.com/leftshiftlabs/anastro/blob/main/docs/spec.md#182-authentication)
sections.
