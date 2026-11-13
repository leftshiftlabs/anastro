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

## Edit servers and use your own key

Pick **Edit** on a server in Settings to change its name, URL, authentication or project access.
Changing its URL or OAuth identity disconnects existing accounts. Credentials are never shown
back to the browser.

```sh
anastroctl mcp edit linear --new-name issues --project api
anastroctl mcp add private https://mcp.example.com/sse --auth user_header
anastroctl mcp connect private --header 'Authorization: -'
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

## Use Anastro from an MCP client

Add your cluster's HTTPS UI address followed by `/mcp` to the client, such as
`https://anastro.example.com/mcp`. Sign in to Anastro and choose the projects and tools to grant.
Access lasts one hour; revoke it earlier in **Settings → API tokens**. Calls use your current
project roles. A client cannot grant itself credentials or bypass an approval through MCP.

## Next

- [Threads](/using/threads/): approvals and allow rules.
- The full design: [Remote MCP servers](https://github.com/leftshiftlabs/anastro/blob/main/docs/spec.md#199-remote-mcp-servers) in the spec.
