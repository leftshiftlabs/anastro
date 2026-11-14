import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { CircleAlert, KeyRound } from "lucide-react";
import { useState } from "react";
import {
  AccountChangedError,
  api,
  call,
  callWithSensitiveStateLease,
  errorMessage,
  runWithSensitiveStateLease,
  waitWithSensitiveStateLease,
} from "@/api/client";
import { methodsQuery } from "@/api/queries";
import { Field } from "@/components/settings-layout";
import { Or, StandaloneHeader, StandalonePage } from "@/components/standalone";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { sensitiveStateLease } from "@/lib/account-generation";
import { clearSensitiveAccountState } from "@/lib/account-storage";
import { providerLabel } from "@/lib/auth";
import { browserName } from "@/lib/browser";
import { cancelled, createPasskey, passkeysSupported } from "@/lib/webauthn";

/** Where the link's token waits while the browser is at an OIDC provider. */
const PENDING = "anastro_enroll_token";

/**
 * The link's token: in the fragment, so it reaches no server log; else the
 * one kept for an OIDC provider's return (which comes back without it).
 */
function linkToken() {
  const fragment = decodeURIComponent(window.location.hash.replace(/^#/, ""));
  if (fragment) return fragment;
  try {
    return window.sessionStorage.getItem(PENDING) ?? "";
  } catch {
    return "";
  }
}

/**
 * An invite or recovery link (§18.3): register a passkey with it, and be
 * signed in. An invite makes your user, with a passkey or by signing in with
 * an OIDC provider; a recovery link adds a passkey to the one you lost
 * access to.
 */
export function Enroll({ error }: { error?: string }) {
  const qc = useQueryClient();
  const navigate = useNavigate();
  const [token] = useState(linkToken);
  const info = useQuery({
    queryKey: ["enrollment"],
    queryFn: () => call(api.POST("/v1/auth/enrollments/lookup", { body: { token } })),
    retry: false,
  });
  const methods = useQuery(methodsQuery).data;
  const [userName, setUserName] = useState("");
  const [keyName, setKeyName] = useState(browserName());
  const wantedName = () => (info.data?.kind === "invite" && userName.trim() ? userName.trim() : undefined);
  const enroll = useMutation({
    mutationFn: async () => {
      const lease = sensitiveStateLease();
      const user_name = wantedName();
      return runWithSensitiveStateLease(lease, async () => {
        const started = await callWithSensitiveStateLease(lease, () =>
          api.POST("/v1/auth/enrollments/passkeys", { body: { token, user_name } }),
        );
        const credential = await started.commit(({ options }) =>
          waitWithSensitiveStateLease(lease, () => createPasskey(options as Record<string, unknown>)),
        );
        const completed = await credential.commit((value) =>
          started.commit(({ challenge }) =>
            callWithSensitiveStateLease(lease, () =>
              api.POST("/v1/auth/enrollments/passkeys/complete", {
                body: { token, challenge, credential: value as never, name: keyName, user_name, browser: browserName() },
              }),
            ),
          ),
        );
        return completed.commit((value) => value);
      });
    },
    onSuccess: (result) => {
      try {
        result.commit(() => {
          clearSensitiveAccountState();
          forget();
          window.history.replaceState(window.history.state, "", window.location.pathname);
          qc.removeQueries();
          void navigate({ to: "/" });
        });
      } catch (error) {
        if (!(error instanceof AccountChangedError)) throw error;
      }
    },
  });
  const oidc = useMutation({
    mutationFn: async (provider: string) => {
      const lease = sensitiveStateLease();
      return callWithSensitiveStateLease(lease, () =>
        api.POST("/v1/auth/enrollments/oidc", {
          body: { token, provider, user_name: wantedName(), name: browserName() },
        }),
      );
    },
    onSuccess: (result) => {
      try {
        result.commit(({ url }) => {
          try {
            window.sessionStorage.setItem(PENDING, token);
          } catch {
            // Without storage a failed return just can't show the invite again.
          }
          window.location.assign(url);
        });
      } catch (error) {
        if (!(error instanceof AccountChangedError)) throw error;
      }
    },
  });
  const i = info.data;
  const providers = i?.kind === "invite" ? (methods?.oidc ?? []) : [];
  return (
    <StandalonePage>
      <div className="space-y-6">
        {error && (
          <Alert variant="error">
            <CircleAlert />
            <AlertDescription className="text-error-foreground">{error}</AlertDescription>
          </Alert>
        )}
        {info.isPending ? (
          <>
            <StandaloneHeader title="Opening your link…" />
            <div className="h-24 animate-pulse rounded-xl bg-border/60" />
          </>
        ) : info.isError || !i ? (
          <StandaloneHeader title="This link doesn't work" description={errorMessage(info.error)} />
        ) : (
          <form
            className="space-y-5"
            onSubmit={(e) => {
              e.preventDefault();
              enroll.mutate();
            }}
          >
            <StandaloneHeader
              context={i.kind === "invite" ? "Invite" : "Account recovery"}
              title={i.kind === "invite" ? `Join ${i.org ?? "Anastro"}` : `Recover ${i.user ?? "your account"}`}
              description={
                i.kind === "invite"
                  ? `${i.email} is invited as ${i.role}${i.project ? `, and ${i.project_role} on ${i.project}` : ""}. Create a passkey to sign in${providers.length ? ", or sign in with a provider" : ""}.`
                  : "Create a new passkey to sign in with."
              }
            />
            <div className="space-y-3">
              {i.kind === "invite" && (
                <Field label="Your name">
                  <Input aria-label="Your name" value={userName} placeholder={i.email ?? ""} onChange={(e) => setUserName(e.target.value)} />
                </Field>
              )}
              <Field label="Passkey name" hint="So you can tell your passkeys apart later.">
                <Input aria-label="Passkey name" value={keyName} onChange={(e) => setKeyName(e.target.value)} />
              </Field>
            </div>
            <div className="space-y-2">
              <Button type="submit" size="lg" className="w-full" disabled={!passkeysSupported() || enroll.isPending || !keyName.trim()}>
                <KeyRound /> Create a passkey
              </Button>
              {providers.length > 0 && <Or />}
              {providers.map((p) => (
                <Button
                  variant="outline"
                  size="lg"
                  key={p.name}
                  type="button"
                  className="w-full"
                  disabled={oidc.isPending}
                  onClick={() => oidc.mutate(p.name)}
                >
                  Continue with {providerLabel(p.name)}
                </Button>
              ))}
            </div>
            {enroll.isError && !cancelled(enroll.error) && <p className="text-xs text-error-foreground">{errorMessage(enroll.error)}</p>}
            {oidc.isError && <p className="text-xs text-error-foreground">{errorMessage(oidc.error)}</p>}
            <p className="text-xs text-muted-foreground">Expires {new Date(i.expires_at).toLocaleString()}. It works once.</p>
          </form>
        )}
      </div>
    </StandalonePage>
  );
}

function forget() {
  try {
    window.sessionStorage.removeItem(PENDING);
  } catch {
    // Nothing kept.
  }
}
