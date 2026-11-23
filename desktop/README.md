# iPhone builds and device checks

`just ios build` builds the web UI before compiling the iOS app. The binary
includes that UI and connects to the cluster with the phone's enrolled device
key. It can launch from its icon without a Mac, development server, copied UI
directory or environment variables. Direct Cargo builds must build `web/dist`
first with `pnpm --filter @anastro/web build`.

`ANASTRO_DESKTOP_UI` and `ANASTRO_DESKTOP_DEV_URL` remain explicit development
overrides. The old `ui-override/` directory is no longer loaded automatically.

After returning from another app, the app restores its loopback listeners and
cluster connection while keeping the current page, open controls and browser
session. It refreshes the page's data after reconnecting. WebKit process loss
also reloads the page and signs the web view in again. Concurrent recovery
events share one reconnect, and a process-loss event still requests a reload
if foreground recovery is already running. Ordinary window focus changes do
not reconnect, so native file pickers and camera permission dialogs can return
to the page that opened them.
Launches and foreground recovery retry a dropped connection up to four times
while the phone's network wakes up, with a fresh session on each attempt. Each
attempt dials every control plane at once, so a node that's down or slow
doesn't delay the others. When none answers, the app takes the nodes' current
addresses from the cluster's signed well-known document for the next attempt,
so a phone paired before the relays moved still finds them.

The device suite checks repeated background returns, a cold launch, thread
long-press actions and the model chooser. Install the app and enroll the phone
first, then unlock it and run:

```sh
cd desktop/tests/ios
xcodegen generate
xcodebuild -project AnastroMobileAudit.xcodeproj -scheme MobileAudit \
  -destination 'platform=iOS,name=<phone>' \
  -allowProvisioningUpdates DEVELOPMENT_TEAM=<team> test
```

The tests use the installed app without development launch variables. They
open existing threads and menus but do not send messages or edit thread data.
