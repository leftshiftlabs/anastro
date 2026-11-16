/**
 * The iPhone app's notifications (§15.7), when the UI runs in it: whether
 * iOS lets the app notify, whether the cluster has the phone's token, and
 * the ways to turn them on. Elsewhere, `phone` is null. Its own module, so
 * tests that mock `@/lib/desktop` needn't know about it.
 */

type Invoke = (cmd: string, args?: Record<string, unknown>) => Promise<unknown>;

/** Tauri rejects with the command's error string, not an Error. */
const failure = (e: unknown) => {
  throw e instanceof Error ? e : new Error(String(e));
};

const internals = (globalThis as { __TAURI_INTERNALS__?: { invoke: Invoke } }).__TAURI_INTERNALS__;

export type PushPermission = "not_determined" | "denied" | "authorized" | "provisional" | "ephemeral";

export type PushStatus = {
  permission: PushPermission;
  /** APNs gave the app a device token. */
  registered: boolean;
  /** The cluster took that token. */
  sent: boolean;
  error?: string | null;
};

const onPhone = !!internals && typeof navigator !== "undefined" && /iPhone|iPad|iPod/.test(navigator.userAgent);

export const phone =
  internals && onPhone
    ? {
        /** What iOS allows and whether the cluster has the token. */
        pushStatus() {
          return internals.invoke("push_status").catch(failure) as Promise<PushStatus>;
        },
        /** Ask to notify (iOS prompts only the first time), register, and send the token. */
        enablePush() {
          return internals.invoke("push_enable").catch(failure) as Promise<PushStatus>;
        },
        /** The app's page in iOS Settings, where refused notifications are allowed again. */
        openSettings() {
          void internals.invoke("push_open_settings").catch(() => {});
        },
      }
    : null;
