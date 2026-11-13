import { createPrivateKey, createPublicKey } from "node:crypto";
import { base64url, enrollLink, hex, newDeviceKey, phoneNodes, qrPath } from "./phone-link";

const fromBase64url = (s: string) => Uint8Array.from(Buffer.from(s.replace(/-/g, "+").replace(/_/g, "/"), "base64"));

describe("connecting a phone", () => {
  it("makes a seed whose public key is the endpoint ID", async () => {
    const { seed, endpointId } = await newDeviceKey();
    expect(seed).toHaveLength(32);
    expect(endpointId).toMatch(/^[0-9a-f]{64}$/);
    const der = Buffer.concat([Buffer.from("302e020100300506032b657004220420", "hex"), Buffer.from(seed)]);
    const jwk = createPublicKey(createPrivateKey({ key: der, format: "der", type: "pkcs8" })).export({ format: "jwk" });
    expect(hex(fromBase64url(jwk.x!))).toBe(endpointId);
  });

  it("puts the key and nodes in the link's fragment", () => {
    const seed = new Uint8Array(32).fill(7);
    const link = enrollLink(seed, "cluster", [{ name: "cp1", node_id: "ab", relay: "https://r.example.com/" }]);
    expect(link).toMatch(/^anastro:\/\/enroll#[A-Za-z0-9_-]+$/);
    const payload = JSON.parse(new TextDecoder().decode(fromBase64url(link.split("#")[1])));
    expect(payload).toEqual({ v: 1, key: base64url(seed), context: "cluster", nodes: [{ name: "cp1", node_id: "ab", relay: "https://r.example.com/" }] });
    expect(fromBase64url(payload.key)).toEqual(seed);
  });

  it("carries each node's direct addresses, and leaves out what it hasn't", () => {
    const link = enrollLink(new Uint8Array(32), "home", [
      { name: "cp1", node_id: "ab", relay: "http://10.0.0.1:3340/", addrs: ["10.0.0.1:7444"] },
      { name: "cp2", node_id: "cd", relay: null, addrs: [] },
    ]);
    const payload = JSON.parse(new TextDecoder().decode(fromBase64url(link.split("#")[1])));
    expect(payload.nodes).toEqual([
      { name: "cp1", node_id: "ab", relay: "http://10.0.0.1:3340/", addrs: ["10.0.0.1:7444"] },
      { name: "cp2", node_id: "cd" },
    ]);
  });

  it("names the cluster's nodes as the proxy reaches them, without its workers", () => {
    const proxy = [
      { name: "cp1", node_id: "a", relay: "http://10.0.0.1:3340/", addrs: ["10.0.0.1:7444"] },
      { name: "cp2", node_id: "b", relay: null, addrs: ["10.0.0.2:7444"] },
      { name: "w1", node_id: "w", relay: "http://10.0.0.1:3340/", addrs: ["10.0.0.9:7444"] },
    ];
    const cluster = [
      { name: "cp1", node_id: "a", relay: "https://r1.example.com/" },
      { name: "cp2", node_id: "b", relay: "https://r2.example.com/" },
      { name: "cp3", node_id: "c", relay: "https://r3.example.com/" },
    ];
    expect(phoneNodes(proxy, cluster)).toEqual([
      proxy[0],
      { ...proxy[1], relay: "https://r2.example.com/" },
      cluster[2],
    ]);
    expect(phoneNodes(proxy, [])).toEqual(proxy);
  });

  it("draws a QR code big enough for three nodes", () => {
    const nodes = ["cp1", "cp2", "cp3"].map((name) => ({ name, node_id: "f".repeat(64), relay: `https://${name}.relay.example.com/` }));
    const { size, path } = qrPath(enrollLink(new Uint8Array(32), "cluster", nodes));
    expect(size).toBeGreaterThan(21);
    expect(size).toBeLessThanOrEqual(117);
    expect(path).toMatch(/^M\d+,\d+h1v1h-1z/);
  });
});
