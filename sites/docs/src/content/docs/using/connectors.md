---
title: Connectors
description: Give threads tools from remote MCP servers such as Linear or Sentry, and connect your own account to them.
sidebar:
  order: 10
---

Threads can use tools from **connectors**: remote MCP servers such as Linear, Sentry, GitHub's
MCP server, or one of your own. Connectors are added once per org. The cluster is the MCP client:
it holds the credentials and calls the server for the thread, so they never reach the agent or a
machine.

:::note
This page is about Anastro using MCP servers. To use Anastro from an MCP client such as Claude
Code, see [MCP server](/using/mcp/).
:::

## Add a connector

Org owners and admins add connectors in **Settings → Connectors → Add**: enter the URL, pick
**Check**, then name it and choose how it authenticates. From the CLI:

```sh
anastroctl connector add linear https://mcp.linear.app/mcp
anastroctl connector add internal https://mcp.example.com/mcp --header 'Authorization: -'   # value from stdin
anastroctl connector add sentry https://mcp.sentry.dev/mcp --project api --project web
```

The server must speak MCP's Streamable HTTP or legacy HTTP+SSE transport over `https://`, at a public address. Adding
it checks first that it answers, and whether it describes OAuth.

| Authentication | Who it acts as |
|---|---|
| No authentication | Nobody in particular |
| Shared header | One header (`Authorization: Bearer …`, `X-API-Key: …`) that everyone in the org shares |
| Header, per user | Each person supplies their own header; threads use the acting-as person's credential |
| OAuth | Each person connects their own account, and threads act as that person |

For an OAuth server whose authorization server doesn't register clients itself, pass a client you
registered by hand with `--client-id` and `--client-secret-file`. Register the exact redirect URI
returned by Connect, including its server and issuer query parameters. Older manual registrations
need this URI added before reconnecting. `--project` limits a server to
some projects; by default every project in the org can use it.

```sh
anastroctl connector list               # the org's servers, and your status on each
anastroctl connector delete linear      # and everyone's connection to it
```

## Connect your account

For an OAuth server, each person connects their own account. In **Settings → Connectors**, pick
**Connect** on the server, approve on its authorization page, and you're sent back. **Reconnect**
appears if a connection stops working ("Needs authorization").

With [the Cloudflare tunnel](/operate/networking/#cloudflare-tunnel) on, the authorization server
sends your browser to the cluster's hooks hostname, and the app or `anastroctl` that started Connect
finishes it over iroh: the desktop and iPhone apps come back by themselves, and `connector connect`
waits until you've approved. For a server whose client you registered by hand, register the exact
redirect URI Connect shows. Without the tunnel, the browser comes back to `anastroctl ui` or the
app's web UI, so connect from there:

```sh
anastroctl connector connect linear
anastroctl connector tools linear       # the tools, as you see them
anastroctl connector disconnect linear
```

## What threads get

- Each tool appears to the agent as `mcp__<server>__<tool>`, with the server's own description.
- A thread uses the connection of the person it acts for, so the agent can do on Linear what that
  person can, and no more.
- Servers that person hasn't connected are named to the agent, so it can tell you to connect one in
  **Settings → Connectors** when the task needs it.
- Each call is a row in the thread's log under the server's name ("linear · create issue"). In
  supervised mode it waits for approval; **Always allow in this project** allows that tool from
  then on.
- Every call is in the audit log with the server, tool, thread and person, but never the arguments
  or results.

## Edit servers and use your own key

Pick **Edit** on a server in Settings to change its name, URL, authentication or project access.
Changing its URL or OAuth identity disconnects existing accounts. Credentials are never shown
back to the browser.

```sh
anastroctl connector edit linear --new-name issues --project api
anastroctl connector add private https://mcp.example.com/sse --auth user_header
anastroctl connector connect private --header 'Authorization: -'
```

## Resources, prompts and server questions

Expand a server's tools in Settings to browse its resources and prompt templates. Agents can also
browse and read them through `mcp_request`. A remote prompt is returned as data for review.

A remote server may ask you for information or request a model response. Its request appears above
the thread's composer with the server's name. Only the person the thread acts as can answer it.
Never provide passwords or API tokens through these forms. Sampling asks you to review the prompt
before generation and the response before sharing it, even in full-access threads. It uses your
org's default model and shares no conversation context automatically.

Elicitation supports flat forms with string, number, integer and boolean fields, string choices,
length limits and numeric bounds. Schemas with other constraints are rejected. URL-mode elicitation
and image or audio sampling are not supported. Each review expires after four minutes.

## Next

- [Threads](/using/threads/): approvals and allow rules.
- [MCP server](/using/mcp/): use Anastro itself from an MCP client.
- The full design: [Connectors](https://github.com/leftshiftlabs/anastro/blob/main/docs/spec.md#199-connectors-remote-mcp-servers) in the spec.
