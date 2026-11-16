import type { components } from "@/api/cluster";
import { qrcodegen } from "./vendor/qrcodegen";

/** A node as a client file names it (§5.5); a proxy also knows its direct addresses. */
export type ClientNode = components["schemas"]["ClientNode"] & { addrs?: string[] };

/** A new device key: the Ed25519 seed for the phone, and its endpoint ID (hex public key). */
export async function newDeviceKey(): Promise<{ seed: Uint8Array; endpointId: string }> {
  const pair = (await crypto.subtle.generateKey({ name: "Ed25519" }, true, ["sign", "verify"])) as CryptoKeyPair;
  const pub = new Uint8Array(await crypto.subtle.exportKey("raw", pair.publicKey));
  // PKCS #8 for Ed25519 is a fixed 16-byte header, then the 32-byte seed.
  const pkcs8 = new Uint8Array(await crypto.subtle.exportKey("pkcs8", pair.privateKey));
  return { seed: pkcs8.slice(-32), endpointId: hex(pub) };
}

/** An API key's secret as anastroctl takes it (`ANASTRO_KEY`): `anastro_sk_` and the seed in lowercase base32. */
export function apiKeySecret(seed: Uint8Array): string {
  const alphabet = "abcdefghijklmnopqrstuvwxyz234567";
  let bits = 0;
  let value = 0;
  let out = "";
  for (const b of seed) {
    value = (value << 8) | b;
    bits += 8;
    while (bits >= 5) {
      out += alphabet[(value >>> (bits - 5)) & 31];
      bits -= 5;
    }
  }
  if (bits > 0) out += alphabet[(value << (5 - bits)) & 31];
  return `anastro_sk_${out}`;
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
 * The link the QR code carries, which the app takes as its pairing key and
 * client file: everything it needs to connect, in the fragment. The format
 * is `crates/anastroctl/src/phone.rs`, which `anastroctl account device
 * connect-phone` also makes.
 */
export function enrollLink(seed: Uint8Array, context: string, nodes: ClientNode[]): string {
  const node = ({ name, node_id, relay, addrs }: ClientNode) => ({
    name,
    node_id,
    ...(relay ? { relay } : {}),
    ...(addrs?.length ? { addrs } : {}),
  });
  const payload = { v: 1, key: base64url(seed), context, nodes: nodes.map(node) };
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
 * The cluster's control-plane nodes, the ones that answer a device, as this
 * browser's proxy reaches them (`anastroctl ui`, the desktop app: their
 * relays and direct addresses), else as the cluster names their relays.
 */
export async function reachableNodes(fromCluster: ClientNode[]): Promise<ClientNode[]> {
  try {
    const res = await fetch("/.anastroctl/nodes", { headers: { accept: "application/json" } });
    if (res.ok && res.headers.get("content-type")?.includes("application/json")) {
      const nodes = (await res.json()) as ClientNode[];
      if (Array.isArray(nodes) && nodes.length) return phoneNodes(nodes, fromCluster);
    }
  } catch {
    // Not behind a proxy.
  }
  return fromCluster;
}

/**
 * The proxy's nodes that the cluster names, with the cluster's relay where
 * the proxy has none. The proxy's client file may list workers too, which
 * answer only an operator.
 */
export function phoneNodes(fromProxy: ClientNode[], fromCluster: ClientNode[]): ClientNode[] {
  if (!fromCluster.length) return fromProxy;
  return fromCluster.map((c) => {
    const ours = fromProxy.find((n) => n.node_id === c.node_id);
    return ours ? { ...ours, relay: ours.relay ?? c.relay } : c;
  });
}
