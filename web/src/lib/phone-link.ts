import type { components } from "@/api/cluster";
import { qrcodegen } from "./vendor/qrcodegen";

export type ClientNode = components["schemas"]["ClientNode"];

/** A new device key: the Ed25519 seed for the phone, and its endpoint ID (hex public key). */
export async function newDeviceKey(): Promise<{ seed: Uint8Array; endpointId: string }> {
  const pair = (await crypto.subtle.generateKey({ name: "Ed25519" }, true, ["sign", "verify"])) as CryptoKeyPair;
  const pub = new Uint8Array(await crypto.subtle.exportKey("raw", pair.publicKey));
  // PKCS #8 for Ed25519 is a fixed 16-byte header, then the 32-byte seed.
  const pkcs8 = new Uint8Array(await crypto.subtle.exportKey("pkcs8", pair.privateKey));
  return { seed: pkcs8.slice(-32), endpointId: hex(pub) };
}

export function hex(bytes: Uint8Array): string {
  return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
}

export function base64url(bytes: Uint8Array): string {
  let s = "";
  for (const b of bytes) s += String.fromCharCode(b);
  return btoa(s).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

/**
 * The link the QR code carries, which the app takes as its device key and
 * client file (desktop/src/enroll.rs). Everything is in the fragment.
 */
export function enrollLink(seed: Uint8Array, context: string, nodes: ClientNode[]): string {
  const payload = { v: 1, key: base64url(seed), context, nodes: nodes.map(({ name, node_id, relay }) => ({ name, node_id, relay })) };
  return `anastro://enroll#${base64url(new TextEncoder().encode(JSON.stringify(payload)))}`;
}

/** `text` as a QR code: its size in modules and an SVG path of the dark ones. */
export function qrPath(text: string): { size: number; path: string } {
  const qr = qrcodegen.QrCode.encodeText(text, qrcodegen.QrCode.Ecc.MEDIUM);
  let path = "";
  for (let y = 0; y < qr.size; y++) for (let x = 0; x < qr.size; x++) if (qr.getModule(x, y)) path += `M${x},${y}h1v1h-1z`;
  return { size: qr.size, path };
}

/**
 * The nodes as this browser's proxy reaches them (`anastroctl ui`, the
 * desktop app), else as the cluster names their relays.
 */
export async function reachableNodes(fromCluster: ClientNode[]): Promise<ClientNode[]> {
  try {
    const res = await fetch("/.anastroctl/nodes", { headers: { accept: "application/json" } });
    if (res.ok && res.headers.get("content-type")?.includes("application/json")) {
      const nodes = (await res.json()) as ClientNode[];
      if (Array.isArray(nodes) && nodes.length) return nodes;
    }
  } catch {
    // Not behind a proxy.
  }
  return fromCluster;
}
