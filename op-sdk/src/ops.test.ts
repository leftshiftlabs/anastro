import { AuthExpiredError, type Item, ItemCategory, ItemFieldType, RateLimitExceededError } from "@1password/sdk";
import { describe, expect, test, vi } from "vitest";
import { category, classify, type Connect, handle, OpError, type SdkClient } from "./ops";

const vault = { id: "v1", name: "Anastro – acme" };

function item(over: Partial<Item> = {}): Item {
  return {
    id: "i1",
    title: "Stripe",
    category: ItemCategory.ApiCredentials,
    vaultId: "v1",
    fields: [
      { id: "credential", title: "credential", fieldType: ItemFieldType.Concealed, value: "sk_1" },
      { id: "f2", title: "live", sectionId: "s1", fieldType: ItemFieldType.Concealed, value: "sk_2" },
    ],
    sections: [{ id: "s1", title: "keys" }],
    notes: "",
    tags: ["anastro"],
    websites: [],
    version: 3,
    files: [],
    createdAt: new Date(0),
    updatedAt: new Date(0),
    ...over,
  };
}

function fake(over: { items?: Partial<SdkClient["items"]>; vaults?: Partial<SdkClient["vaults"]>; secrets?: Partial<SdkClient["secrets"]> } = {}) {
  const client = {
    vaults: { list: vi.fn(async () => [{ id: "v1", title: "Anastro – acme" }]), ...over.vaults },
    items: {
      list: vi.fn(async () => [{ id: "i1", title: "Stripe", category: ItemCategory.ApiCredentials, tags: ["anastro"] }]),
      get: vi.fn(async () => item()),
      create: vi.fn(async (p: { title: string }) => item({ id: "new", title: p.title })),
      put: vi.fn(async (i: Item) => i),
      ...over.items,
    },
    secrets: { resolveAll: vi.fn(), ...over.secrets },
  } as unknown as SdkClient;
  const connect: Connect = vi.fn(async () => client);
  return { client, connect };
}

describe("operations", () => {
  test("vaults and items by name, never values", async () => {
    const { connect } = fake();
    expect(await handle(connect, "vaults", { token: "ops_x" })).toEqual([vault]);
    expect(await handle(connect, "items", { token: "ops_x", vault })).toEqual([{ id: "i1", title: "Stripe", category: "API_CREDENTIAL", tags: ["anastro"] }]);
    expect(connect).toHaveBeenCalledWith("ops_x");
  });

  test("an item by title, its fields labelled and in their sections, notes as notesPlain", async () => {
    const { client, connect } = fake({ items: { get: vi.fn(async () => item({ notes: "rotate monthly" })) } });
    expect(await handle(connect, "item", { token: "t", vault, item: "Stripe" })).toEqual({
      id: "i1",
      title: "Stripe",
      category: "API_CREDENTIAL",
      fields: [
        { id: "credential", label: "credential", value: "sk_1" },
        { id: "f2", label: "live", value: "sk_2", section: { id: "s1", label: "keys" } },
        { id: "notesPlain", label: "notesPlain", value: "rotate monthly" },
      ],
    });
    expect(client.items.get).toHaveBeenCalledWith("v1", "i1");
  });

  test("an item that isn't there", async () => {
    const { connect } = fake();
    await expect(handle(connect, "item", { token: "t", vault, item: "nope" })).rejects.toMatchObject({
      code: "not_found",
      message: 'no item "nope" in vault "Anastro – acme"',
    });
  });

  test("resolves references in one batch, each failure on its own", async () => {
    const resolveAll = vi.fn(async () => ({
      individualResponses: {
        "op://a/Stripe/credential": { content: { secret: "sk_1", itemId: "i1", vaultId: "v1" } },
        "op://a/Gone/credential": { error: { type: "parsing", message: "no item matched" } },
      },
    }));
    const { connect } = fake({ secrets: { resolveAll } as never });
    const refs = ["op://a/Stripe/credential", "op://a/Gone/credential", "op://a/Missing/x"];
    expect(await handle(connect, "resolve", { token: "t", references: refs })).toEqual({
      values: { "op://a/Stripe/credential": "sk_1" },
      errors: { "op://a/Gone/credential": "parsing: no item matched", "op://a/Missing/x": "1Password didn't answer for it" },
    });
    expect(resolveAll).toHaveBeenCalledTimes(1);
  });

  test("saves an API credential with its host", async () => {
    const { client, connect } = fake();
    await handle(connect, "save", { token: "t", vault, title: "ios-app · KEY", kind: "api-credential", value: "sk_9", host: "api.stripe.com", tags: ["anastro"] });
    expect(client.items.create).toHaveBeenCalledWith({
      vaultId: "v1",
      title: "ios-app · KEY",
      tags: ["anastro"],
      category: ItemCategory.ApiCredentials,
      fields: [
        { id: "credential", title: "credential", fieldType: ItemFieldType.Concealed, value: "sk_9" },
        { id: "hostname", title: "hostname", fieldType: ItemFieldType.Text, value: "api.stripe.com" },
      ],
      notes: undefined,
    });
  });

  test("a secure note's value is its notes", async () => {
    const { client, connect } = fake();
    await handle(connect, "save", { token: "t", vault, title: "cert", kind: "secure-note", value: "-----BEGIN" });
    expect(client.items.create).toHaveBeenCalledWith(expect.objectContaining({ category: ItemCategory.SecureNote, fields: [], notes: "-----BEGIN" }));
  });

  test("replacing keeps the item's other fields and its version", async () => {
    const { client, connect } = fake();
    await handle(connect, "save", { token: "t", vault, title: "Stripe", kind: "api-credential", value: "sk_new", replace: "i1" });
    const put = vi.mocked(client.items.put).mock.calls[0]![0];
    expect(put.version).toBe(3);
    expect(put.fields.map((f) => [f.id, f.value])).toEqual([
      ["f2", "sk_2"],
      ["credential", "sk_new"],
    ]);
  });
});

describe("errors", () => {
  test("a request without a token or an operation", async () => {
    const { connect } = fake();
    await expect(handle(connect, "vaults", {})).rejects.toMatchObject({ code: "invalid" });
    await expect(handle(connect, "toString", { token: "t" })).rejects.toMatchObject({ code: "not_found" });
    expect(connect).not.toHaveBeenCalled();
  });

  test("a refused token breaks its connection; other failures don't", () => {
    for (const m of [
      "invalid service account token, please make sure you provide a valid service account token as parameter: x",
      "bad service account token, please rotate it: x",
      "service account token had invalid format, please create another token: x",
      "you are not authenticated",
    ]) {
      expect(classify(new Error(m)).code, m).toBe("auth");
    }
    expect(classify(new AuthExpiredError("expired")).code).toBe("auth");
    expect(classify(new RateLimitExceededError("rate limit exceeded")).toJSON()).toEqual({ code: "rate_limited", retry_after: 60 });
    expect(classify(new Error("resource not found")).code).toBe("not_found");
    expect(classify(new Error("you don't have the right permissions to access this resource")).code).toBe("failed");
    expect(classify(new Error("error sending request: connection refused")).code).toBe("failed");
  });

  test("errors are opd's OpError", () => {
    expect(new OpError("auth", "no").toJSON()).toEqual({ code: "auth", detail: "no" });
    expect(new OpError("auth", "no").status).toBe(403);
    expect(new OpError("failed", "no").status).toBe(502);
  });

  test("categories as the CLI and Connect name them", () => {
    expect(category(ItemCategory.ApiCredentials)).toBe("API_CREDENTIAL");
    expect(category(ItemCategory.SecureNote)).toBe("SECURE_NOTE");
    expect(category(ItemCategory.Login)).toBe("LOGIN");
  });
});
