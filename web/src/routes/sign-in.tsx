import { CodeBox } from "@/components/page";
import { StandaloneHeader, StandalonePage } from "@/components/standalone";

/**
 * Not signed in (§18.2). Browsers don't sign in: the UI is opened through a
 * device, by `anastroctl ui` or the desktop app, which forwards every request
 * as that device. This page says how to open it again.
 */
export function SignIn() {
  return (
    <StandalonePage>
      <div className="space-y-5">
        <StandaloneHeader
          title="Open Anastro from your device"
          description="This browser isn't signed in. Anastro's web UI opens through a signed-in device: the desktop app, or this command."
        />
        <CodeBox>anastroctl ui</CodeBox>
        <p className="text-xs text-muted-foreground">
          A new device signs in with <code>anastroctl login</code>, then one of your devices approves it.
        </p>
      </div>
    </StandalonePage>
  );
}
