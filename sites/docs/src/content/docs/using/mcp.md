---
title: MCP server
description: Use Anastro's projects, threads and machines from an MCP client such as Claude Code or Cursor, through anastroctl.
sidebar:
  order: 10
---

Anastro is an MCP server: an MCP client on your computer, such as Claude Code, Cursor or a desktop
app, can use your projects, threads and machines as tools. This page is about clients using
Anastro. To give Anastro's threads tools from other MCP servers, see [Connectors](/using/connectors/).

## Add it to a client

The client launches `anastroctl mcp serve`, which speaks MCP on stdin and stdout and reaches the
cluster over iroh as this device. Sign the device in first with `anastroctl login`.

```sh
claude mcp add anastro -- anastroctl mcp serve
```

Clients configured with JSON take the same command:

```json
{
  "mcpServers": {
    "anastro": { "command": "anastroctl", "args": ["mcp", "serve"] }
  }
}
```

With several clusters, choose one with `--context`, or `ANASTRO_CONTEXT` in the client's
environment.

### From the desktop app

Without `anastroctl`, point the client at the [desktop app](/using/apps/)'s binary instead:
`mcp serve` runs the same server, with no window, as the device the app signs in as and the
cluster it last showed (or `ANASTRO_CONTEXT`). On macOS:

```sh
claude mcp add anastro -- /Applications/Anastro.app/Contents/MacOS/anastro mcp serve
```

```json
{
  "mcpServers": {
    "anastro": {
      "command": "/Applications/Anastro.app/Contents/MacOS/anastro",
      "args": ["mcp", "serve"]
    }
  }
}
```

On Linux and Windows, use the installed `anastro` binary's path. If the app isn't signed in to a
cluster, the command prints why and exits, and the client shows the server as failed.

## What it can do

- The tools are the API's project, thread and machine operations: `get_project`,
  `list_threads`, `create_thread`, `send_message`, `create_machine` and others.
- Each call is a request by your device, checked against your current roles and audited like any
  other.
- A tool call never counts as a fresh sign-in. Sensitive actions that need you to confirm it's you
  are refused, and a client can't make credentials such as tokens or passkeys.

## Hosted clients

Hosted clients, such as connectors on claude.ai or ChatGPT, can't use Anastro yet. They need a
public HTTPS endpoint, which is planned as an option. See [Limitations](/reference/limitations/).

## Next

- [Connectors](/using/connectors/): tools from Linear, Sentry and other MCP servers, for threads.
- [CLI](/using/cli/): signing in a device and choosing a context.
