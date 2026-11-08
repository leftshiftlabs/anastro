import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { useEffect, useRef, useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import type { WebLogin } from "@/api/types";
import { Button } from "@/components/ui/button";

const POLL_MS = 2_000;

/** `Firefox on macOS`, for the approver and the session list. */
export function browserName(ua = navigator.userAgent): string {
  const browser = /Edg\//.test(ua)
    ? "Edge"
    : /Firefox\//.test(ua)
      ? "Firefox"
      : /Chrome\//.test(ua)
        ? "Chrome"
        : /Safari\//.test(ua)
          ? "Safari"
          : "Browser";
  const os = /Mac OS X/.test(ua)
    ? "macOS"
    : /Windows/.test(ua)
      ? "Windows"
      : /Android/.test(ua)
        ? "Android"
        : /iPhone|iPad/.test(ua)
          ? "iOS"
          : /Linux/.test(ua)
            ? "Linux"
            : "";
  return os ? `${browser} on ${os}` : browser;
}

/**
 * Signing in (§18.2): until passkeys and OIDC, one of your devices approves
 * the code this page shows, the way a new device is approved (§18.3).
 */
export function SignIn() {
  const qc = useQueryClient();
  const navigate = useNavigate();
  const [login, setLogin] = useState<WebLogin>();
  const [expired, setExpired] = useState(false);
  const start = useMutation({
    mutationFn: () => call(api.POST("/v1/auth/web-logins", { body: { name: browserName() } })),
    onSuccess: (l) => {
      setExpired(false);
      setLogin(l);
    },
  });
  const { mutate } = start;
  // Once, even when StrictMode runs effects twice.
  const started = useRef(false);
  useEffect(() => {
    if (started.current) return;
    started.current = true;
    mutate();
  }, [mutate]);

  useEffect(() => {
    if (!login) return;
    let stopped = false;
    const poll = async () => {
      while (!stopped) {
        await new Promise((r) => setTimeout(r, POLL_MS));
        if (stopped) return;
        try {
          const { status } = await call(api.POST("/v1/auth/web-logins/complete", { body: { secret: login.secret } }));
          if (status === "signed_in") {
            // Everything cached so far was read signed out.
            qc.removeQueries();
            void navigate({ to: "/" });
            return;
          }
          if (status === "expired") {
            setExpired(true);
            return;
          }
        } catch {
          // apid restarting: keep polling until the code expires.
        }
      }
    };
    void poll();
    return () => {
      stopped = true;
    };
  }, [login, qc, navigate]);

  return (
    <div className="flex h-dvh items-center justify-center">
      <div className="w-full max-w-md space-y-5 rounded-xl border bg-panel p-8">
        <div>
          <h1 className="text-lg font-medium">Sign in to Anastro</h1>
          <p className="mt-1 text-muted">Approve this browser from a device that's already signed in.</p>
        </div>
        {start.isError ? (
          <p className="text-red-400">{errorMessage(start.error)}</p>
        ) : !login ? (
          <div className="h-24 animate-pulse rounded-md bg-border/60" />
        ) : expired ? (
          <div className="space-y-3">
            <p className="text-muted">That code expired.</p>
            <Button variant="default" onClick={() => start.mutate()}>
              Get a new code
            </Button>
          </div>
        ) : (
          <div className="space-y-4">
            <div
              data-testid="login-code"
              className="rounded-lg border bg-background py-4 text-center font-mono text-3xl tracking-[0.3em]"
            >
              {login.code}
            </div>
            <div className="space-y-1">
              <p className="text-muted">Run on a signed-in device:</p>
              <pre className="rounded-md bg-background px-3 py-2 font-mono text-xs">
                anastroctl sessions approve {login.code}
              </pre>
            </div>
            <p className="text-xs text-muted">
              Waiting for approval… The code expires at {new Date(login.expires_at).toLocaleTimeString()}.
            </p>
          </div>
        )}
      </div>
    </div>
  );
}
