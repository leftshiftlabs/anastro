import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate, useRouter } from "@tanstack/react-router";
import { CircleAlert, KeyRound } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import {
  AccountChangedError,
  api,
  callWithSensitiveStateLease,
  errorMessage,
  type SensitiveStateResult,
  waitWithSensitiveStateLease,
} from "@/api/client";
import { methodsQuery } from "@/api/queries";
import type { WebLogin } from "@/api/types";
import { CodeBox, CopyButton } from "@/components/page";
import { Or, StandaloneHeader, StandalonePage } from "@/components/standalone";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { sensitiveStateLease, sensitiveStateLeaseIsCurrent } from "@/lib/account-generation";
import { clearSensitiveAccountState } from "@/lib/account-storage";
import { providerLabel, signInWithPasskey, startOidc } from "@/lib/auth";
import { browserName } from "@/lib/browser";
import { sameOriginPath } from "@/lib/same-origin-path";
import { cancelled, passkeysSupported } from "@/lib/webauthn";

export { browserName };

const POLL_MS = 2_000;

/**
 * Signing in (§18.2): a passkey, a configured OIDC provider, or a code one
 * of your devices approves, the way a new device is approved (§18.3).
 */
export function SignIn({ error, returnTo }: { error?: string; returnTo?: string }) {
  const qc = useQueryClient();
  const navigate = useNavigate();
  const m = useQuery(methodsQuery).data;
  const signedIn = () => {
    // Everything cached so far was read signed out.
    clearSensitiveAccountState();
    qc.removeQueries();
    if (returnTo) window.location.assign(sameOriginPath(returnTo));
    else void navigate({ to: "/" });
  };
  const passkey = useMutation({
    mutationFn: () => signInWithPasskey(browserName()),
    onSuccess: (result) => {
      try {
        result.commit(signedIn);
      } catch (error) {
        if (!(error instanceof AccountChangedError)) throw error;
      }
    },
  });
  const oidc = useMutation({
    mutationFn: (provider: string) => startOidc(provider, "sign-in", browserName(), returnTo),
    onSuccess: (result) => {
      try {
        result.commit(({ url }) => window.location.assign(url));
      } catch (error) {
        if (!(error instanceof AccountChangedError)) throw error;
      }
    },
  });
  const viaAccess = () => {
    const lease = sensitiveStateLease();
    return callWithSensitiveStateLease(lease, () => api.POST("/v1/auth/cloudflare-access/sign-in", { body: { name: browserName() } }));
  };
  const access = useMutation({
    mutationFn: viaAccess,
    onSuccess: (result) => {
      try {
        result.commit(signedIn);
      } catch (error) {
        if (!(error instanceof AccountChangedError)) throw error;
      }
    },
  });
  // Behind Cloudflare Access, try it once by itself, quietly.
  const done = useRef(signedIn);
  done.current = signedIn;
  const triedAccess = useRef(false);
  useEffect(() => {
    if (!m?.cloudflare_access || triedAccess.current) return;
    triedAccess.current = true;
    viaAccess().then((result) => {
      try {
        result.commit(done.current);
      } catch {
        // The button can report a current failure; the automatic attempt stays quiet.
      }
    });
  }, [m?.cloudflare_access]);
  const failed = passkey.error && !cancelled(passkey.error) ? passkey.error : (oidc.error ?? access.error);

  const methods = m && (m.passkeys || m.oidc.length > 0 || m.cloudflare_access);
  return (
    <StandalonePage>
      <div className="space-y-6">
        <StandaloneHeader title="Sign in" description="With a passkey, your identity provider, or a code a signed-in device approves." />
        {error && (
          <Alert variant="error">
            <CircleAlert />
            <AlertDescription className="text-error-foreground">{error}</AlertDescription>
          </Alert>
        )}
        {methods && (
          <div className="space-y-2">
            {m.passkeys && passkeysSupported() && (
              <Button size="lg" className="w-full" disabled={passkey.isPending} onClick={() => passkey.mutate()}>
                <KeyRound /> Sign in with a passkey
              </Button>
            )}
            {m.oidc.map((p) => (
              <Button size="lg" variant="outline" key={p.name} className="w-full" disabled={oidc.isPending} onClick={() => oidc.mutate(p.name)}>
                Continue with {providerLabel(p.name)}
              </Button>
            ))}
            {m.cloudflare_access && (
              <Button size="lg" variant="outline" className="w-full" disabled={access.isPending} onClick={() => access.mutate()}>
                Continue with Cloudflare Access
              </Button>
            )}
            {failed && <p className="text-xs text-error-foreground">{errorMessage(failed)}</p>}
          </div>
        )}
        {methods && <Or />}
        <DeviceCode onSignedIn={signedIn} />
      </div>
    </StandalonePage>
  );
}

/**
 * Where the OIDC callback sends the browser: the provider's redirect can't
 * carry this origin's session cookie, so this same-origin request finishes
 * the sign-in, replacing any session the browser had (§18.2).
 */
export function SignInFinish() {
  const qc = useQueryClient();
  const router = useRouter();
  const finish = useMutation({
    mutationFn: () => {
      const lease = sensitiveStateLease();
      return callWithSensitiveStateLease(lease, () => api.POST("/v1/auth/oidc/finish"));
    },
    onSuccess: (result) => {
      try {
        result.commit(({ return_to }) => {
          // Everything cached so far was read as someone else, or nobody.
          clearSensitiveAccountState();
          qc.removeQueries();
          // An invite accepted with OIDC is used up.
          try {
            window.sessionStorage.removeItem("anastro_enroll_token");
          } catch {
            // Nothing kept.
          }
          router.history.replace(sameOriginPath(return_to));
        });
      } catch (error) {
        if (!(error instanceof AccountChangedError)) throw error;
      }
    },
  });
  const { mutate } = finish;
  const started = useRef(false);
  useEffect(() => {
    if (started.current) return;
    started.current = true;
    // OIDC sign-in may replace a still-valid session with another account.
    clearSensitiveAccountState();
    mutate();
  }, [mutate]);
  return (
    <StandalonePage>
      {finish.isError ? (
        <div className="space-y-5">
          <StandaloneHeader title="Couldn't sign you in" />
          <Alert variant="error">
            <CircleAlert />
            <AlertDescription className="text-error-foreground">{errorMessage(finish.error)}</AlertDescription>
          </Alert>
          <Button variant="outline" className="w-full" render={<a href="/sign-in" />}>
            Back to sign in
          </Button>
        </div>
      ) : (
        <div className="space-y-5">
          <StandaloneHeader title="Signing you in…" />
          <Spinner size="md" tone="muted" />
        </div>
      )}
    </StandalonePage>
  );
}

/** A code this page shows, for a signed-in device to approve. */
function DeviceCode({ onSignedIn }: { onSignedIn(): void }) {
  const live = useRef(false);
  const createRequest = useRef<AbortController | undefined>(undefined);
  useEffect(() => {
    live.current = true;
    return () => {
      live.current = false;
      // StrictMode immediately remounts this effect. Let that replay keep the
      // one creation request, but abort it after a real unmount.
      queueMicrotask(() => {
        if (!live.current) createRequest.current?.abort();
      });
    };
  }, []);

  const [pending, setPending] = useState<{ lease: number; result: SensitiveStateResult<WebLogin> }>();
  const [expired, setExpired] = useState(false);
  const start = useMutation({
    mutationFn: async () => {
      const lease = sensitiveStateLease();
      if (!live.current || !sensitiveStateLeaseIsCurrent(lease)) throw new AccountChangedError();
      const controller = new AbortController();
      createRequest.current = controller;
      let result: SensitiveStateResult<WebLogin>;
      try {
        result = await callWithSensitiveStateLease(lease, () =>
          api.POST("/v1/auth/web-logins", { body: { name: browserName() }, signal: controller.signal }),
        );
      } finally {
        if (createRequest.current === controller) createRequest.current = undefined;
      }
      return { lease, result };
    },
    onSuccess: ({ lease, result }) => {
      if (!live.current) return;
      try {
        result.commit(() => {
          if (!live.current) return;
          setExpired(false);
          setPending({ lease, result });
        });
      } catch (error) {
        if (!(error instanceof AccountChangedError)) throw error;
      }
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

  const done = useRef(onSignedIn);
  done.current = onSignedIn;
  useEffect(() => {
    if (!pending) return;
    const { lease, result } = pending;
    let stopped = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let resolveSleep: (() => void) | undefined;
    let request: AbortController | undefined;
    const current = () => live.current && !stopped && sensitiveStateLeaseIsCurrent(lease);
    const wake = () => {
      if (timer !== undefined) clearTimeout(timer);
      timer = undefined;
      const resolve = resolveSleep;
      resolveSleep = undefined;
      resolve?.();
    };
    const sleep = () =>
      new Promise<void>((resolve) => {
        resolveSleep = resolve;
        timer = setTimeout(wake, POLL_MS);
      });
    const poll = async (login: WebLogin) => {
      while (current()) {
        try {
          if (!current()) return;
          const waited = await waitWithSensitiveStateLease(lease, sleep);
          if (!current()) return;
          const controller = new AbortController();
          request = controller;
          let status: SensitiveStateResult<{ status: "pending" | "signed_in" | "expired" }>;
          try {
            status = await waited.commit(() =>
              callWithSensitiveStateLease(lease, () =>
                api.POST("/v1/auth/web-logins/complete", { body: { secret: login.secret }, signal: controller.signal }),
              ),
            );
          } finally {
            if (request === controller) request = undefined;
          }
          const finished = status.commit(({ status: value }) => {
            if (!current()) return;
            if (value === "signed_in") done.current();
            if (value === "expired") setExpired(true);
            return value !== "pending";
          });
          if (finished) return;
        } catch (error) {
          if (!current()) return;
          if (error instanceof AccountChangedError) return;
          // apid restarting: keep polling until the code expires.
        }
      }
    };
    try {
      result.commit((login) => void poll(login));
    } catch (error) {
      if (!(error instanceof AccountChangedError)) throw error;
    }
    return () => {
      stopped = true;
      request?.abort();
      wake();
    };
  }, [pending]);

  let login: WebLogin | undefined;
  try {
    pending?.result.commit((value) => {
      login = value;
    });
  } catch (error) {
    if (!(error instanceof AccountChangedError)) throw error;
  }

  return (
    <div className="space-y-3">
      <div>
        <p className="font-medium">Approve this browser from a signed-in device</p>
        <p className="text-xs text-muted-foreground">In Settings → Devices & sessions there, or with anastroctl.</p>
      </div>
      {start.isError ? (
        <p className="text-error-foreground">{errorMessage(start.error)}</p>
      ) : !login ? (
        <div className="h-20 animate-pulse rounded-xl bg-border/60" />
      ) : expired ? (
        <div className="space-y-3">
          <p className="text-muted-foreground">That code expired.</p>
          <Button variant="outline" className="w-full" onClick={() => start.mutate()}>
            Get a new code
          </Button>
        </div>
      ) : (
        <div className="space-y-3">
          <div
            data-testid="login-code"
            className="rounded-xl border bg-background py-4 text-center font-mono text-3xl tracking-[0.3em] dark:bg-input/32"
          >
            {login.code}
          </div>
          <div className="flex items-center gap-2">
            <CodeBox className="flex-1">anastroctl account session approve {login.code}</CodeBox>
            <CopyButton text={`anastroctl account session approve ${login.code}`} />
          </div>
          <p className="flex items-center gap-2 text-xs text-muted-foreground" role="status">
            <Spinner size="sm" /> Waiting for approval… The code expires at {new Date(login.expires_at).toLocaleTimeString()}.
          </p>
        </div>
      )}
    </div>
  );
}
