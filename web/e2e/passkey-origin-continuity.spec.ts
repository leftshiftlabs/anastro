import { createServer, type Server } from "node:http";
import type { AddressInfo } from "node:net";
import { expect, test } from "@playwright/test";

const RP_ID = "anastro.localhost";
const FIRST_HOST = "11111111111111111111111111111111.anastro.localhost";
const NEXT_HOST = "22222222222222222222222222222222.anastro.localhost";

async function origin(host: string): Promise<{ server: Server; url: string }> {
  const server = createServer((_req, res) => {
    res.setHeader("content-type", "text/html; charset=utf-8");
    res.end("<!doctype html><title>passkey origin</title>");
  });
  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
  return {
    server,
    url: `http://${host}:${(server.address() as AddressInfo).port}`,
  };
}

async function close(server: Server) {
  await new Promise<void>((resolve, reject) =>
    server.close((error) => (error ? reject(error) : resolve())),
  );
}

test("Chromium keeps an anastro.localhost passkey across randomized hosts and ports", async ({
  context,
  page,
}) => {
  const first = await origin(FIRST_HOST);
  const next = await origin(NEXT_HOST);
  const cdp = await context.newCDPSession(page);

  try {
    await cdp.send("WebAuthn.enable");
    await cdp.send("WebAuthn.addVirtualAuthenticator", {
      options: {
        protocol: "ctap2",
        transport: "internal",
        hasResidentKey: true,
        hasUserVerification: true,
        isUserVerified: true,
        automaticPresenceSimulation: true,
      },
    });

    await page.goto(first.url);
    const registered = await page.evaluate(async (rpId) => {
      const credential = (await navigator.credentials.create({
        publicKey: {
          challenge: Uint8Array.from({ length: 32 }, (_, i) => i + 1),
          rp: { id: rpId, name: "Anastro" },
          user: {
            id: Uint8Array.from([9, 8, 7, 6]),
            name: "admin@example.test",
            displayName: "Admin",
          },
          pubKeyCredParams: [{ type: "public-key", alg: -7 }],
          authenticatorSelection: {
            authenticatorAttachment: "platform",
            residentKey: "required",
            userVerification: "required",
          },
          attestation: "none",
          timeout: 10_000,
        },
      })) as PublicKeyCredential;
      return credential.id;
    }, RP_ID);

    await page.goto(next.url);
    const signedIn = await page.evaluate(async (rpId) => {
      const credential = (await navigator.credentials.get({
        publicKey: {
          challenge: Uint8Array.from({ length: 32 }, (_, i) => 255 - i),
          rpId,
          userVerification: "required",
          timeout: 10_000,
        },
      })) as PublicKeyCredential;
      const response = credential.response as AuthenticatorAssertionResponse;
      return {
        id: credential.id,
        userHandle: response.userHandle ? Array.from(new Uint8Array(response.userHandle)) : null,
      };
    }, RP_ID);

    expect(new URL(first.url).hostname).not.toBe(new URL(next.url).hostname);
    expect(new URL(first.url).port).not.toBe(new URL(next.url).port);
    expect(signedIn.id).toBe(registered);
    expect(signedIn.userHandle).toEqual([9, 8, 7, 6]);
  } finally {
    await cdp.send("WebAuthn.disable").catch(() => undefined);
    await Promise.all([close(first.server), close(next.server)]);
  }
});
