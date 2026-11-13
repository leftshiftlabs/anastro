---
title: MCP servers
description: Give threads tools from remote MCP servers such as Linear or Sentry, and connect your own account to them.
sidebar:
  order: 10
---

Threads can use tools from remote **MCP servers**: Linear, Sentry, GitHub's MCP server, or one of
your own. Servers are added once per org. The cluster is the MCP client: it holds the credentials
and calls the server for the thread, so they never reach the agent or a machine.

## Add a server

Org owners and admins add servers in **Settings → MCP servers → Add server**: enter the URL, pick
**Check**, then name it and choose how it authenticates. From the CLI:

```sh
anastroctl mcp add linear https://mcp.linear.app/mcp
anastroctl mcp add internal https://mcp.example.com/mcp --header 'Authorization: -'   # value from stdin
anastroctl mcp add sentry https://mcp.sentry.dev/mcp --project api --project web
```

The server must speak MCP's Streamable HTTP transport over `https://`, at a public address. Adding
it checks first that it answers, and whether it describes OAuth.

| Authentication | Who it acts as |
|---|---|
| No authentication | Nobody in particular |
| Shared header | One header (`Authorization: Bearer …`, `X-API-Key: …`) that everyone in the org shares |
| OAuth | Each person connects their own account, and threads act as that person |

For an OAuth server whose authorization server doesn't register clients itself, pass a client you
registered by hand with `--client-id` and `--client-secret-file`. `--project` limits a server to
some projects; by default every project in the org can use it.

```sh
anastroctl mcp list               # the org's servers, and your status on each
anastroctl mcp delete linear      # and everyone's connection to it
```

## Connect your account

For an OAuth server, each person connects their own account. In **Settings → MCP servers**, pick
**Connect** on the server, approve on its authorization page, and you're sent back. **Reconnect**
appears if a connection stops working ("Needs authorization").

From the CLI, `mcp connect` prints the URL to open; the authorization server sends your browser back
to the cluster's web UI:

```sh
anastroctl mcp connect linear
anastroctl mcp tools linear       # the tools, as you see them
anastroctl mcp disconnect linear
```

## What threads get

- Each tool appears to the agent as `mcp__<server>__<tool>`, with the server's own description.
- A thread uses the connection of the person it acts for, so the agent can do on Linear what that
  person can, and no more.
- Servers that person hasn't connected are named to the agent, so it can tell you to connect one in
  **Settings → MCP servers** when the task needs it.
- Each call is a row in the thread's log under the server's name ("linear · create issue"). In
  supervised mode it waits for approval; **Always allow in this project** allows that tool from
  then on.
- Every call is in the audit log with the server, tool, thread and person, but never the arguments
  or results.

:::note[Not yet]
Anastro as an MCP server for your own MCP clients; servers that only speak the older HTTP+SSE
transport; editing a server in place (remove it and add it again); and a shared header per person
rather than per org.
:::

## Next

- [Threads](/using/threads/): approvals and allow rules.
- The full design: [Remote MCP servers](https://github.com/leftshiftlabs/anastro/blob/main/docs/spec.md#199-remote-mcp-servers) in the spec.
