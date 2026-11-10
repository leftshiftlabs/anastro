import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate, useRouter } from "@tanstack/react-router";
import { KeyRound } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import { methodsQuery } from "@/api/queries";
import type { WebLogin } from "@/api/types";
import { Button } from "@/components/ui/button";
import { providerLabel, signInWithPasskey, startOidc } from "@/lib/auth";
import { browserName } from "@/lib/browser";
import { cancelled, passkeysSupported } from "@/lib/webauthn";

export { browserName };

const POLL_MS = 2_000;

/**
 * Signing in (§18.2): a passkey, a configured OIDC provider, or a code one
 * of your devices approves, the way a new device is approved (§18.3).
 */
export function SignIn({ error }: { error?: string }) {
  const qc = useQueryClient();
  const navigate = useNavigate();
  const m = useQuery(methodsQuery).data;
  const signedIn = () => {
    // Everything cached so far was read signed out.
    qc.removeQueries();
    void navigate({ to: "/" });
  };
  const passkey = useMutation({
    mutationFn: () => signInWithPasskey(browserName()),
    onSuccess: signedIn,
  });
  const oidc = useMutation({ mutationFn: (provider: string) => startOidc(provider, "sign-in", browserName()) });
  const viaAccess = () => call(api.POST("/v1/auth/cloudflare-access/sign-in", { body: { name: browserName() } }));
  const access = useMutation({ mutationFn: viaAccess, onSuccess: signedIn });
  // Behind Cloudflare Access, try it once by itself, quietly.
  const done = useRef(signedIn);
  done.current = signedIn;
  const triedAccess = useRef(false);
  useEffect(() => {
    if (!m?.cloudflare_access || triedAccess.current) return;
    triedAccess.current = true;
    viaAccess().then(
      () => done.current(),
      () => {},
    );
  }, [m?.cloudflare_access]);
  const failed = passkey.error && !cancelled(passkey.error) ? passkey.error : (oidc.error ?? access.error);

  return (
    <div className="flex h-dvh items-center justify-center">
      <div className="w-full max-w-md space-y-5 rounded-xl border bg-card p-8">
        <h1 className="text-lg font-medium">Sign in to Anastro</h1>
        {error && (
          <p role="alert" className="rounded-md border border-red-500/40 px-3 py-2 text-red-400">
            {error}
          </p>
        )}
        {m && (m.passkeys || m.oidc.length > 0 || m.cloudflare_access) && (
          <div className="space-y-2">
            {m.passkeys && passkeysSupported() && (
              <Button
                variant="default"
                className="w-full justify-center"
                disabled={passkey.isPending}
                onClick={() => passkey.mutate()}
              >
                <KeyRound className="size-4" /> Sign in with a passkey
              </Button>
            )}
            {m.oidc.map((p) => (
              <Button variant="outline"
                key={p.name}
                className="w-full justify-center"
                disabled={oidc.isPending}
                onClick={() => oidc.mutate(p.name)}
              >
                Continue with {providerLabel(p.name)}
              </Button>
            ))}
            {m.cloudflare_access && (
              <Button variant="outline" className="w-full justify-center" disabled={access.isPending} onClick={() => access.mutate()}>
                Continue with Cloudflare Access
              </Button>
            )}
            {failed && <p className="text-xs text-red-400">{errorMessage(failed)}</p>}
          </div>
        )}
        <DeviceCode onSignedIn={signedIn} />
      </div>
    </div>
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
    mutationFn: () => call(api.POST("/v1/auth/oidc/finish")),
    onSuccess: ({ return_to }) => {
      // Everything cached so far was read as someone else, or nobody.
      qc.removeQueries();
      // An invite accepted with OIDC is used up.
      try {
        window.sessionStorage.removeItem("anastro_enroll_token");
      } catch {
        // Nothing kept.
      }
      router.history.replace(return_to.startsWith("/") && !return_to.startsWith("//") ? return_to : "/");
    },
  });
  const { mutate } = finish;
  const started = useRef(false);
  useEffect(() => {
    if (started.current) return;
    started.current = true;
    mutate();
  }, [mutate]);
  return (
    <div className="flex h-dvh items-center justify-center">
      <div className="w-full max-w-md space-y-4 rounded-xl border bg-card p-8">
        {finish.isError ? (
          <>
            <h1 className="text-lg font-medium">Couldn't sign you in</h1>
            <p role="alert" className="text-red-400">
              {errorMessage(finish.error)}
            </p>
            <a href="/sign-in" className="text-primary">
              Back to sign in
            </a>
          </>
        ) : (
          <p className="text-muted-foreground">Signing you in…</p>
        )}
      </div>
    </div>
  );
}

/** A code this page shows, for a signed-in device to approve. */
function DeviceCode({ onSignedIn }: { onSignedIn(): void }) {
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

  const done = useRef(onSignedIn);
  done.current = onSignedIn;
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
            done.current();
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
  }, [login]);

  return (
    <div className="space-y-3">
      <p className="text-muted-foreground">Or approve this browser from a device that's already signed in.</p>
      {start.isError ? (
        <p className="text-red-400">{errorMessage(start.error)}</p>
      ) : !login ? (
        <div className="h-24 animate-pulse rounded-md bg-border/60" />
      ) : expired ? (
        <div className="space-y-3">
          <p className="text-muted-foreground">That code expired.</p>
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
            <p className="text-muted-foreground">Run on a signed-in device:</p>
            <pre className="rounded-md bg-background px-3 py-2 font-mono text-xs">anastroctl sessions approve {login.code}</pre>
          </div>
          <p className="text-xs text-muted-foreground">
            Waiting for approval… The code expires at {new Date(login.expires_at).toLocaleTimeString()}.
          </p>
        </div>
      )}
    </div>
  );
}
