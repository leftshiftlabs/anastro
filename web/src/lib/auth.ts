// Signing in and confirming it's you (§18.2): passkeys and OIDC providers.
import { api, callWithSensitiveStateLease, waitWithSensitiveStateLease } from "@/api/client";
import { sensitiveStateLease } from "./account-generation";
import { sameOriginPath } from "./same-origin-path";
import { createPasskey, getPasskey } from "./webauthn";

/** Sign this browser in with any passkey registered here. */
export async function signInWithPasskey(name: string) {
  const lease = sensitiveStateLease();
  const { challenge, options } = await callWithSensitiveStateLease(lease, () => api.POST("/v1/auth/passkeys/sign-ins"));
  const credential = await waitWithSensitiveStateLease(lease, getPasskey(options as Record<string, unknown>));
  return callWithSensitiveStateLease(lease, () =>
    api.POST("/v1/auth/passkeys/sign-ins/complete", { body: { challenge, credential: credential as never, name } }),
  );
}

/** Register a passkey for yourself at this hostname. */
export async function registerPasskey(name: string) {
  const lease = sensitiveStateLease();
  const { challenge, options } = await callWithSensitiveStateLease(lease, () => api.POST("/v1/auth/passkeys/registrations"));
  const credential = await waitWithSensitiveStateLease(lease, createPasskey(options as Record<string, unknown>));
  return callWithSensitiveStateLease(lease, () =>
    api.POST("/v1/auth/passkeys", { body: { challenge, credential: credential as never, name } }),
  );
}

/** Confirm it's you with one of your passkeys, for sensitive actions. */
export async function reauthWithPasskey(lease = sensitiveStateLease()) {
  const { challenge, options } = await callWithSensitiveStateLease(lease, () => api.POST("/v1/auth/passkeys/reauths"));
  const credential = await waitWithSensitiveStateLease(lease, getPasskey(options as Record<string, unknown>));
  return callWithSensitiveStateLease(lease, () =>
    api.POST("/v1/auth/passkeys/reauths/complete", { body: { challenge, credential: credential as never } }),
  );
}

export type OidcPurpose = "sign-in" | "reauth" | "link";

/** Go to an OIDC provider; it sends the browser back to `returnTo`. */
export async function startOidc(provider: string, purpose: OidcPurpose, name: string, returnTo = "/", lease = sensitiveStateLease()) {
  const opts = { params: { path: { provider } }, body: { name, return_to: sameOriginPath(returnTo) } };
  const { url } = await callWithSensitiveStateLease(lease, () =>
    purpose === "sign-in"
      ? api.POST("/v1/auth/oidc/{provider}/sign-in", opts)
      : purpose === "reauth"
        ? api.POST("/v1/auth/oidc/{provider}/reauth", opts)
        : api.POST("/v1/auth/oidc/{provider}/link", opts),
  );
  window.location.assign(url);
}

/** `google` → `Google`. */
export const providerLabel = (name: string) => name.charAt(0).toUpperCase() + name.slice(1);
