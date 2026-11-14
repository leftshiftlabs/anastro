import { afterEach, expect, test, vi } from "vitest";
import { AccountChangedError } from "@/api/client";
import { fakeApi } from "@/test/fake-api";
import { invalidateSensitiveStateLeases } from "./account-generation";
import { reauthWithPasskey, registerPasskey } from "./auth";

const creationOptions = { publicKey: { challenge: "AQ", user: { id: "Ag" } } };
const requestOptions = { publicKey: { challenge: "Aw" } };

const registrationCredential = {
  id: "registration-credential",
  rawId: new Uint8Array([4]).buffer,
  type: "public-key",
  response: {
    attestationObject: new Uint8Array([5]).buffer,
    clientDataJSON: new Uint8Array([6]).buffer,
    getTransports: () => ["internal"],
  },
  getClientExtensionResults: () => ({}),
} as unknown as PublicKeyCredential;

const assertionCredential = {
  id: "assertion-credential",
  rawId: new Uint8Array([7]).buffer,
  type: "public-key",
  response: {
    authenticatorData: new Uint8Array([8]).buffer,
    clientDataJSON: new Uint8Array([9]).buffer,
    signature: new Uint8Array([10]).buffer,
    userHandle: new Uint8Array([11]).buffer,
  },
  getClientExtensionResults: () => ({}),
} as unknown as PublicKeyCredential;

const originalCredentials = Object.getOwnPropertyDescriptor(navigator, "credentials");

afterEach(() => {
  if (originalCredentials) Object.defineProperty(navigator, "credentials", originalCredentials);
  else delete (navigator as unknown as { credentials?: CredentialsContainer }).credentials;
});

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((done, fail) => {
    resolve = done;
    reject = fail;
  });
  return { promise, reject, resolve };
}

function credentials(value: { create?: () => Promise<PublicKeyCredential>; get?: () => Promise<PublicKeyCredential> }) {
  Object.defineProperty(navigator, "credentials", { configurable: true, value });
}

test("account invalidation while passkey creation is pending blocks registration completion", async () => {
  const pending = deferred<PublicKeyCredential>();
  const create = vi.fn(() => pending.promise);
  credentials({ create });
  const api = fakeApi({
    "POST /v1/auth/passkeys/registrations": { challenge: "alice-registration", options: creationOptions },
    "POST /v1/auth/passkeys": { id: "must-not-complete" },
  });

  const registration = registerPasskey("Alice's key");
  await vi.waitFor(() => expect(create).toHaveBeenCalledOnce());
  invalidateSensitiveStateLeases();
  pending.resolve(registrationCredential);

  const result = await registration;
  expect(() => result.commit((value) => value)).toThrow(AccountChangedError);
  expect(api.find("POST", "/v1/auth/passkeys")).toHaveLength(0);
});

test("account invalidation while passkey assertion is pending blocks reauthentication completion", async () => {
  const pending = deferred<PublicKeyCredential>();
  const get = vi.fn(() => pending.promise);
  credentials({ get });
  const api = fakeApi({
    "POST /v1/auth/passkeys/reauths": { challenge: "alice-reauth", options: requestOptions },
    "POST /v1/auth/passkeys/reauths/complete": { user: "alice" },
  });

  const reauthentication = reauthWithPasskey();
  await vi.waitFor(() => expect(get).toHaveBeenCalledOnce());
  invalidateSensitiveStateLeases();
  pending.resolve(assertionCredential);

  const result = await reauthentication;
  expect(() => result.commit((value) => value)).toThrow(AccountChangedError);
  expect(api.find("POST", "/v1/auth/passkeys/reauths/complete")).toHaveLength(0);
});

test("passkey cancellation after account invalidation reports the stale account", async () => {
  const pending = deferred<PublicKeyCredential>();
  const get = vi.fn(() => pending.promise);
  credentials({ get });
  const api = fakeApi({
    "POST /v1/auth/passkeys/reauths": { challenge: "alice-reauth", options: requestOptions },
    "POST /v1/auth/passkeys/reauths/complete": { user: "alice" },
  });

  const reauthentication = reauthWithPasskey();
  await vi.waitFor(() => expect(get).toHaveBeenCalledOnce());
  invalidateSensitiveStateLeases();
  pending.reject(new DOMException("cancelled", "NotAllowedError"));

  const result = await reauthentication;
  expect(() => result.commit((value) => value)).toThrow(AccountChangedError);
  expect(api.find("POST", "/v1/auth/passkeys/reauths/complete")).toHaveLength(0);
});

test("passkey registration completes while its account generation stays current", async () => {
  const create = vi.fn(async () => registrationCredential);
  credentials({ create });
  const api = fakeApi({
    "POST /v1/auth/passkeys/registrations": { challenge: "registration", options: creationOptions },
    "POST /v1/auth/passkeys": { id: "pk1", name: "Laptop" },
  });

  const result = await registerPasskey("Laptop");
  expect(result.commit((value) => value)).toMatchObject({ id: "pk1", name: "Laptop" });
  expect(api.find("POST", "/v1/auth/passkeys")).toHaveLength(1);
  expect(api.find("POST", "/v1/auth/passkeys")[0].body).toMatchObject({ challenge: "registration", name: "Laptop" });
});

test("passkey reauthentication completes while its account generation stays current", async () => {
  const get = vi.fn(async () => assertionCredential);
  credentials({ get });
  const api = fakeApi({
    "POST /v1/auth/passkeys/reauths": { challenge: "reauth", options: requestOptions },
    "POST /v1/auth/passkeys/reauths/complete": { user: "alice", name: "Alice" },
  });

  const result = await reauthWithPasskey();
  expect(result.commit((value) => value)).toMatchObject({ user: "alice", name: "Alice" });
  expect(api.find("POST", "/v1/auth/passkeys/reauths/complete")).toHaveLength(1);
  expect(api.find("POST", "/v1/auth/passkeys/reauths/complete")[0].body).toMatchObject({ challenge: "reauth" });
});
