import { useMutation, useQuery } from "@tanstack/react-query";
import { useEffect } from "react";
import { ApiError, api, call } from "@/api/client";
import { SettingsRow, SettingsSection } from "@/components/settings-layout";
import { Button } from "@/components/ui/button";
import { type PushPermission, phone } from "@/lib/phone";

const PERMISSION: Record<PushPermission, string> = {
  not_determined: "Not turned on yet.",
  denied: "Turned off for Anastro in iOS Settings.",
  authorized: "On.",
  provisional: "Delivered quietly to Notification Center.",
  ephemeral: "On for now.",
};

/**
 * Settings → Notifications → This phone, in the iPhone app (§15.7): what iOS
 * allows, whether the cluster has the phone's token, turning notifications
 * on, and a test.
 */
export function PhoneNotifications() {
  const status = useQuery({
    queryKey: ["phone-push"],
    queryFn: () => phone!.pushStatus(),
    enabled: !!phone,
  });
  // Back from iOS Settings: what was allowed there shows at once.
  useEffect(() => {
    if (!phone) return;
    const refresh = () => {
      if (document.visibilityState === "visible") void status.refetch();
    };
    document.addEventListener("visibilitychange", refresh);
    window.addEventListener("focus", refresh);
    return () => {
      document.removeEventListener("visibilitychange", refresh);
      window.removeEventListener("focus", refresh);
    };
  }, [status]);
  const enable = useMutation({
    mutationFn: () => phone!.enablePush(),
    onSuccess: () => void status.refetch(),
  });
  const test = useMutation({ mutationFn: () => call(api.POST("/v1/auth/devices/push/test")) });
  if (!phone) return null;
  const s = status.data;
  const on = s && (s.permission === "authorized" || s.permission === "provisional" || s.permission === "ephemeral");
  const registration = !s
    ? null
    : s.sent
      ? "The cluster has this phone's token."
      : s.registered
        ? "Registered with Apple; the cluster doesn't have the token yet."
        : "Not registered for notifications yet.";
  let testResult: string | null = null;
  if (test.error) {
    testResult =
      test.error instanceof ApiError && test.error.status === 503
        ? "The cluster has no APNs key, so it can't notify any phone. Its config needs [push.apns] with the operator's key."
        : test.error.message;
  } else if (test.data) {
    testResult =
      test.data.length === 0
        ? "No phone of yours takes notifications yet."
        : test.data.map((r) => (r.delivered ? `${r.name}: sent` : `${r.name}: not sent (${r.error ?? "unknown"})`)).join(" · ");
  }
  return (
    <SettingsSection title="This phone">
      <SettingsRow
        id="phone-notifications"
        title="Notifications"
        description={status.isError ? `Couldn't read this phone's notification settings: ${status.error.message}` : s ? PERMISSION[s.permission] : "Checking…"}
        control={
          s?.permission === "not_determined" ? (
            <Button size="sm" onClick={() => enable.mutate()} disabled={enable.isPending}>
              Turn on notifications
            </Button>
          ) : s?.permission === "denied" ? (
            <Button size="sm" variant="outline" onClick={() => phone!.openSettings()}>
              Open iOS Settings
            </Button>
          ) : null
        }
      />
      {on && (
        <SettingsRow
          id="phone-push-registration"
          title="Cluster"
          description={s.error && !s.sent ? `${registration} ${s.error}` : registration}
          control={
            s.sent ? null : (
              <Button size="sm" variant="outline" onClick={() => enable.mutate()} disabled={enable.isPending}>
                Register again
              </Button>
            )
          }
        />
      )}
      {on && (
        <SettingsRow
          id="phone-push-test"
          title="Test"
          description={testResult ?? "Send a notification to each of your phones."}
          control={
            <Button size="sm" variant="outline" onClick={() => test.mutate()} disabled={test.isPending}>
              Send a test notification
            </Button>
          }
        />
      )}
    </SettingsSection>
  );
}
