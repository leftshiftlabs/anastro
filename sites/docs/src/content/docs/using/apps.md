---
title: Desktop and iPhone apps
description: Build the native apps, sign in with a device or pairing link, and receive thread notifications.
sidebar:
  order: 11
---

Anastro's native apps put the web UI in a window on macOS, Linux and Windows, and on an iPhone.
They connect over iroh using an enrolled device key. A public HTTPS endpoint is not required
for this connection. There are no published app downloads yet; build from source.

## Run or build the desktop app

From a repository checkout with the [development tools](/contributing/development/):

```sh
just desktop             # use the cluster selected in your client file
just desktop web         # use a local web UI build against that cluster
just desktop-bundle      # package the app with the Tauri CLI
```

Install `tauri-cli` with `cargo install tauri-cli` for packaging. Linux builds also need Tauri's
GTK and WebKit dependencies. The flake's `desktop` package provides a Linux build. macOS signing
and notarization settings are in `desktop/.env.example`; Windows packaging uses the Tauri build
from a Windows environment. Packaging is not a published release channel.

The desktop app shares `anastroctl`'s client file and device key. If you are already signed in
with the CLI, select that cluster in the app. Otherwise, open a link: a sign-in link from a
signed-in browser or device, an invite or a recovery link. The app handles `anastro://enroll` links,
redeems the link for its own key, and saves the cluster in its client file.

The desktop app is also an MCP server for clients such as Claude Code: point them at its
binary with `mcp serve` (see [MCP server](/using/mcp/#from-the-desktop-app)).

Linking your GitHub account or connecting a [connector](/using/connectors/) opens the provider's
page. On macOS and iPhone it opens in a sign-in sheet that only the app receives the result from,
with the browser's existing sign-ins; on Windows and Linux it opens in the browser and comes back to
the app through an `anastro://` link, which carries nothing a provider sent.

Native notifications can open the thread that finished, failed or needs input. Enable them in
**Settings → Notifications**. The desktop tray also shows cluster connection and waiting work.

## Pair an iPhone

Build and install the iOS app using Xcode and the Tauri CLI:

```sh
just ios                 # development in a simulator
just ios build           # build the bundled app
```

The build bundles the UI. An installed app does not need a Mac or development server to launch.
Signing and installation require your own Apple development setup.

1. On a signed-in computer, open **Settings → Devices → Connect a device**.
2. In the iPhone app's welcome screen, scan the QR code, or open the pairing link on the phone.
3. Wait for enrollment. The phone creates its own device key and stores it in the iOS Keychain.

You can also generate a code from the CLI:

```sh
anastroctl account device connect-phone --name "My iPhone"
```

The pairing credential lasts ten minutes and can only enroll the app's device key. Treat the
code or link as a sign-in credential. The browser pairing dialog requires a configured relay. The phone must be able to reach
that relay or a node's direct address; the link does not create a network path. Revoke the phone from **Devices** or
with `anastroctl account device revoke <device>`.

## Notifications on the iPhone

The cluster notifies your phone when one of your threads needs your approval or an answer,
fails, finishes, or reaches its usage limit, with the app running or not. Tapping a
notification opens its thread. The app's icon shows how many threads are waiting on you.
Nothing is shown while the app is in front, where the UI tells you itself.

The app asks to notify once it has connected. To check or change it later, open
**Settings → Notifications → This phone**:

- **Turn on notifications** asks again if you haven't answered yet.
- **Open iOS Settings** appears once notifications are turned off for Anastro: allow them there
  and come back.
- **Send a test notification** sends one to each of your phones and says what Apple made of it.

The cluster needs an APNs key to notify anyone: [`[push.apns]`](/reference/configuration/#pushapns)
with your Apple Developer team, the key's ID, the app's bundle ID and the `.p8` key as a secret
(`anastroctl cluster bundle set push/apns_key < AuthKey_XXXX.p8`). The app must be signed with
that team and bundle ID. `anastroctl account device test-push` sends the same test from a
terminal.

## Work on a small screen

The sidebar becomes a drawer and the right panel becomes a full-width sheet. Thread menus,
approvals and model selection have touch controls. After you return from another app, Anastro
reconnects while preserving the page and open controls. If iOS discards the web process, the app
reloads the UI and signs it in again.

See the [web UI guide](/using/web-ui/) for the panels and [Threads](/using/threads/) for daily work.
