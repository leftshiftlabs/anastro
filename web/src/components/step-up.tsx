import { useQuery } from "@tanstack/react-query";
import { KeyRound } from "lucide-react";
import { useState } from "react";
import { create } from "zustand";
import { errorMessage } from "@/api/client";
import { methodsQuery } from "@/api/queries";
import { providerLabel, reauthWithPasskey, startOidc } from "@/lib/auth";
import { browserName } from "@/lib/browser";
import { cancelled } from "@/lib/webauthn";
import { Button } from "./ui/button";

type StepUp = { reason?: string; done: boolean; request(reason: string): void; finish(): void; close(): void };

/** A sensitive action wanted a fresh sign-in: the prompt, open with its reason. */
export const useStepUp = create<StepUp>()((set) => ({
  reason: undefined,
  done: false,
  request: (reason) => set({ reason, done: false }),
  finish: () => set({ done: true }),
  close: () => set({ reason: undefined, done: false }),
}));

/** Confirm it's you (§18.2): a passkey here, or a linked OIDC identity. */
export function StepUpPrompt() {
  const { reason, done, finish, close } = useStepUp();
  const methods = useQuery({ ...methodsQuery, enabled: reason !== undefined });
  const [error, setError] = useState<string>();
  const [busy, setBusy] = useState(false);
  if (reason === undefined) return null;

  const passkey = async () => {
    setBusy(true);
    setError(undefined);
    try {
      await reauthWithPasskey();
      finish();
    } catch (e) {
      if (!cancelled(e)) setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };
  const oidc = (provider: string) => {
    setError(undefined);
    const here = window.location.pathname + window.location.search;
    startOidc(provider, "reauth", browserName(), here).catch((e) => setError(errorMessage(e)));
  };

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/50" role="dialog" aria-modal="true" aria-labelledby="step-up-title">
      <div className="w-full max-w-sm space-y-4 rounded-xl border bg-card p-6 shadow-xl">
        <div>
          <h2 id="step-up-title" className="font-medium">
            {done ? "Confirmed" : "Confirm it's you"}
          </h2>
          <p className="mt-1 text-muted-foreground">{done ? "Try that again now." : reason}</p>
        </div>
        {done ? (
          <Button variant="default" onClick={close}>
            OK
          </Button>
        ) : (
          <div className="space-y-2">
            {methods.data?.passkeys !== false && (
              <Button variant="default" className="w-full justify-center" disabled={busy} onClick={() => void passkey()}>
                <KeyRound className="size-4" /> Use a passkey
              </Button>
            )}
            {methods.data?.oidc.map((p) => (
              <Button variant="outline" key={p.name} className="w-full justify-center" onClick={() => oidc(p.name)}>
                Continue with {providerLabel(p.name)}
              </Button>
            ))}
            {error && <p className="text-xs text-red-400">{error}</p>}
            <Button variant="ghost" className="w-full justify-center" onClick={close}>
              Cancel
            </Button>
          </div>
        )}
      </div>
    </div>
  );
}
