import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { KeyRound } from "lucide-react";
import { useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import { methodsQuery } from "@/api/queries";
import { Button } from "@/components/ui/button";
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
      const user_name = wantedName();
      const { challenge, options } = await call(api.POST("/v1/auth/enrollments/passkeys", { body: { token, user_name } }));
      const credential = await createPasskey(options as Record<string, unknown>);
      return call(
        api.POST("/v1/auth/enrollments/passkeys/complete", {
          body: { token, challenge, credential: credential as never, name: keyName, user_name, browser: browserName() },
        }),
      );
    },
    onSuccess: () => {
      forget();
      window.history.replaceState(window.history.state, "", window.location.pathname);
      qc.removeQueries();
      void navigate({ to: "/" });
    },
  });
  const oidc = useMutation({
    mutationFn: async (provider: string) => {
      const { url } = await call(
        api.POST("/v1/auth/enrollments/oidc", {
          body: { token, provider, user_name: wantedName(), name: browserName() },
        }),
      );
      try {
        window.sessionStorage.setItem(PENDING, token);
      } catch {
        // Without storage a failed return just can't show the invite again.
      }
      window.location.assign(url);
    },
  });
  const i = info.data;
  const providers = i?.kind === "invite" ? (methods?.oidc ?? []) : [];
  return (
    <div className="flex h-dvh items-center justify-center">
      <div className="w-full max-w-md space-y-5 rounded-xl border bg-card p-8">
        {error && (
          <p role="alert" className="rounded-md border border-red-500/40 px-3 py-2 text-red-400">
            {error}
          </p>
        )}
        {info.isPending ? (
          <div className="h-24 animate-pulse rounded-md bg-border/60" />
        ) : info.isError || !i ? (
          <>
            <h1 className="text-lg font-medium">This link doesn't work</h1>
            <p className="text-muted-foreground">{errorMessage(info.error)}</p>
          </>
        ) : (
          <form
            className="space-y-4"
            onSubmit={(e) => {
              e.preventDefault();
              enroll.mutate();
            }}
          >
            <div>
              <h1 className="text-lg font-medium">
                {i.kind === "invite" ? `Join ${i.org ?? "Anastro"}` : `Recover ${i.user ?? "your account"}`}
              </h1>
              <p className="mt-1 text-muted-foreground">
                {i.kind === "invite"
                  ? `${i.email} is invited as ${i.role}${i.project ? `, and ${i.project_role} on ${i.project}` : ""}. Create a passkey to sign in${providers.length ? ", or sign in with a provider" : ""}.`
                  : "Create a new passkey to sign in with."}
              </p>
            </div>
            {i.kind === "invite" && (
              <label className="block space-y-1">
                <span className="text-xs text-muted-foreground">Your name</span>
                <input
                  aria-label="Your name"
                  value={userName}
                  placeholder={i.email ?? ""}
                  onChange={(e) => setUserName(e.target.value)}
                  className="w-full rounded-md border bg-background px-2 py-1"
                />
              </label>
            )}
            <label className="block space-y-1">
              <span className="text-xs text-muted-foreground">Passkey name</span>
              <input
                aria-label="Passkey name"
                value={keyName}
                onChange={(e) => setKeyName(e.target.value)}
                className="w-full rounded-md border bg-background px-2 py-1"
              />
            </label>
            <Button
              type="submit"
              variant="default"
              className="w-full justify-center"
              disabled={!passkeysSupported() || enroll.isPending || !keyName.trim()}
            >
              <KeyRound className="size-4" /> Create a passkey
            </Button>
            {providers.map((p) => (
              <Button variant="outline"
                key={p.name}
                type="button"
                className="w-full justify-center"
                disabled={oidc.isPending}
                onClick={() => oidc.mutate(p.name)}
              >
                Continue with {providerLabel(p.name)}
              </Button>
            ))}
            {enroll.isError && !cancelled(enroll.error) && <p className="text-xs text-red-400">{errorMessage(enroll.error)}</p>}
            {oidc.isError && <p className="text-xs text-red-400">{errorMessage(oidc.error)}</p>}
            <p className="text-xs text-muted-foreground">Expires {new Date(i.expires_at).toLocaleString()}. It works once.</p>
          </form>
        )}
      </div>
    </div>
  );
}

function forget() {
  try {
    window.sessionStorage.removeItem(PENDING);
  } catch {
    // Nothing kept.
  }
}
