import { useQuery, useQueryClient } from "@tanstack/react-query";
import { CircleAlert, KeyRound } from "lucide-react";
import { useState } from "react";
import { create } from "zustand";
import { AccountChangedError, errorMessage, isStepUp } from "@/api/client";
import { methodsQuery } from "@/api/queries";
import { providerLabel, reauthWithPasskey, startOidc } from "@/lib/auth";
import { clearSensitiveAccountState } from "@/lib/account-storage";
import { sensitiveStateLease, sensitiveStateLeaseIsCurrent } from "@/lib/account-generation";
import { browserName } from "@/lib/browser";
import { cancelled } from "@/lib/webauthn";
import { Alert, AlertDescription } from "./ui/alert";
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

/**
 * Mutations that ask for a fresh sign-in themselves, inside a dialog of
 * their own, set this as their `meta` so the global prompt stays shut.
 */
export const inlineStepUp = { stepUp: "inline" } as const;

/** A passkey here, or a linked OIDC identity: the ways to confirm it's you. */
export function StepUpChoices({ onConfirmed }: { onConfirmed(): void }) {
  const qc = useQueryClient();
  const methods = useQuery(methodsQuery);
  const [error, setError] = useState<string>();
  const [busy, setBusy] = useState(false);
  const passkey = async () => {
    const lease = sensitiveStateLease();
    let stale = false;
    setBusy(true);
    setError(undefined);
    try {
      await reauthWithPasskey(lease);
      if (!sensitiveStateLeaseIsCurrent(lease)) {
        stale = true;
        return;
      }
      onConfirmed();
    } catch (e) {
      if (e instanceof AccountChangedError) {
        stale = true;
        return;
      }
      if (!sensitiveStateLeaseIsCurrent(lease)) throw e;
      if (!cancelled(e)) {
        clearSensitiveAccountState();
        qc.clear();
        setError(errorMessage(e));
      }
    } finally {
      if (!stale) setBusy(false);
    }
  };
  const oidc = (provider: string) => {
    const lease = sensitiveStateLease();
    setError(undefined);
    const here = window.location.pathname + window.location.search;
    startOidc(provider, "reauth", browserName(), here, lease).catch((e) => {
      if (e instanceof AccountChangedError) return;
      if (!sensitiveStateLeaseIsCurrent(lease)) throw e;
      clearSensitiveAccountState();
      qc.clear();
      setError(errorMessage(e));
    });
  };
  return (
    <div className="space-y-2">
      {methods.data?.passkeys !== false && (
        <Button variant="default" className="w-full" disabled={busy} onClick={() => void passkey()}>
          <KeyRound className="size-4" /> Use a passkey
        </Button>
      )}
      {methods.data?.oidc.map((p) => (
        <Button variant="outline" key={p.name} className="w-full" onClick={() => oidc(p.name)}>
          Continue with {providerLabel(p.name)}
        </Button>
      ))}
      {error && <p className="text-xs text-destructive-foreground">{error}</p>}
    </div>
  );
}

/**
 * Inside a dialog, a refusal for want of a fresh sign-in: ask for one there
 * and try again. Any other error is said as it is.
 */
export function ErrorOrStepUp({ error, retry }: { error: unknown; retry(): void }) {
  if (!error) return null;
  if (!isStepUp(error))
    return (
      <Alert variant="error">
        <CircleAlert />
        <AlertDescription className="text-error-foreground">{errorMessage(error)}</AlertDescription>
      </Alert>
    );
  return (
    <div className="space-y-3 rounded-xl border p-4" data-testid="step-up">
      <div>
        <p className="text-sm font-medium">Confirm it's you</p>
        <p className="text-xs text-muted-foreground">{errorMessage(error)}</p>
      </div>
      <StepUpChoices onConfirmed={retry} />
    </div>
  );
}

/** Confirm it's you (§18.2): a passkey here, or a linked OIDC identity. */
export function StepUpPrompt() {
  const { reason, done, finish, close } = useStepUp();
  if (reason === undefined) return null;
  return (
    <div className="dialog-backdrop fixed inset-0 z-50 flex items-center justify-center p-4" role="dialog" aria-modal="true" aria-labelledby="step-up-title">
      <div className="dialog-glass w-full max-w-sm space-y-4 rounded-2xl border p-6">
        <div>
          <h2 id="step-up-title" className="text-lg font-semibold">
            {done ? "Confirmed" : "Confirm it's you"}
          </h2>
          <p className="mt-1 text-sm text-muted-foreground">{done ? "Try that again now." : reason}</p>
        </div>
        {done ? (
          <Button variant="default" className="w-full" onClick={close}>
            OK
          </Button>
        ) : (
          <div className="space-y-2">
            <StepUpChoices onConfirmed={finish} />
            <Button variant="ghost" className="w-full" onClick={close}>
              Cancel
            </Button>
          </div>
        )}
      </div>
    </div>
  );
}
