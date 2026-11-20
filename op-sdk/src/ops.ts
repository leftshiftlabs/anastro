// What opd asks of 1Password (§19.4), done with 1Password's JavaScript SDK.
// Each request carries its service account token and gets a client of its
// own, dropped when it's answered: nothing outlives a request. Items come
// back in the shape opd reads from Connect: fields with an id, a label, a
// value and their section.
import {
  AuthExpiredError,
  type Client,
  type Item,
  ItemCategory,
  type ItemCreateParams,
  type ItemField,
  ItemFieldType,
  RateLimitExceededError,
} from "@1password/sdk";

/** The client's parts these operations use, so tests can fake them. */
export type SdkClient = Pick<Client, "vaults" | "items" | "secrets">;
export type Connect = (token: string) => Promise<SdkClient>;

/** opd's `OpError`, as JSON. */
export class OpError extends Error {
  constructor(
    readonly code: "auth" | "rate_limited" | "not_found" | "invalid" | "failed",
    detail: string,
    readonly retryAfter = 60,
  ) {
    super(detail);
  }

  get status(): number {
    return { auth: 403, rate_limited: 429, not_found: 404, invalid: 400, failed: 502 }[this.code];
  }

  toJSON() {
    return this.code === "rate_limited" ? { code: this.code, retry_after: this.retryAfter } : { code: this.code, detail: this.message };
  }
}

/** What an SDK error means for opd: a refused token breaks its connection. */
export function classify(e: unknown): OpError {
  if (e instanceof OpError) return e;
  if (e instanceof RateLimitExceededError) return new OpError("rate_limited", e.message);
  const message = e instanceof Error ? e.message : String(e);
  if (e instanceof AuthExpiredError) return new OpError("auth", message);
  const lower = message.toLowerCase();
  if (lower.includes("rate limit exceeded")) return new OpError("rate_limited", message);
  if (
    lower.includes("service account token") ||
    lower.includes("you are not authenticated") ||
    lower.includes("auth expired")
  ) {
    return new OpError("auth", message);
  }
  if (lower.includes("resource not found")) return new OpError("not_found", message);
  return new OpError("failed", message);
}

export type Vault = { id: string; name: string };

type Token = { token: string };
type ItemRequest = Token & { vault: Vault; item: string };
type Kind = "api-credential" | "password" | "secure-note" | "document";
type SaveRequest = Token & {
  vault: Vault;
  title: string;
  kind: Kind;
  value: string;
  host?: string | null;
  tags?: string[];
  notes?: string | null;
  replace?: string | null;
};

/** An item as opd reads it. */
type OutItem = {
  id: string;
  title: string;
  category: string;
  fields: { id: string; label: string; value: string; section?: { id: string; label: string } }[];
};

/** `ApiCredentials` → `API_CREDENTIAL`, as the CLI and Connect name them. */
export function category(c: ItemCategory): string {
  if (c === ItemCategory.ApiCredentials) return "API_CREDENTIAL";
  return c.replace(/([a-z])([A-Z])/g, "$1_$2").toUpperCase();
}

/** The SDK keeps an item's notes beside its fields; references name them `notesPlain`. */
function out(item: Item): OutItem {
  const sections = new Map(item.sections.map((s) => [s.id, s.title]));
  const fields: OutItem["fields"] = item.fields.map((f) => {
    const label = f.sectionId ? sections.get(f.sectionId) : undefined;
    return {
      id: f.id,
      label: f.title || f.id,
      value: f.value,
      ...(f.sectionId && label ? { section: { id: f.sectionId, label } } : {}),
    };
  });
  if (item.notes) fields.push({ id: "notesPlain", label: "notesPlain", value: item.notes });
  return { id: item.id, title: item.title, category: category(item.category), fields };
}

const concealed = (id: string, value: string): ItemField => ({ id, title: id, fieldType: ItemFieldType.Concealed, value });
const text = (id: string, value: string): ItemField => ({ id, title: id, fieldType: ItemFieldType.Text, value });

/** The category, fields and notes an agent's save makes (§19.7). */
export function content(req: SaveRequest): Pick<ItemCreateParams, "category" | "fields" | "notes"> {
  switch (req.kind) {
    case "api-credential":
      return {
        category: ItemCategory.ApiCredentials,
        fields: [concealed("credential", req.value), ...(req.host ? [text("hostname", req.host)] : [])],
        notes: req.notes ?? undefined,
      };
    case "password":
      return { category: ItemCategory.Password, fields: [concealed("password", req.value)], notes: req.notes ?? undefined };
    case "secure-note":
    case "document":
      return { category: ItemCategory.SecureNote, fields: [], notes: req.value };
  }
}

/** An item by ID, else by title. */
async function find(client: SdkClient, vault: Vault, item: string): Promise<Item> {
  const items = await client.items.list(vault.id);
  const hit = items.find((i) => i.id === item) ?? items.find((i) => i.title === item);
  if (!hit) throw new OpError("not_found", `no item ${JSON.stringify(item)} in vault ${JSON.stringify(vault.name)}`);
  return client.items.get(vault.id, hit.id);
}

export const operations = {
  async vaults(client: SdkClient): Promise<Vault[]> {
    return (await client.vaults.list()).map((v) => ({ id: v.id, name: v.title }));
  },

  async items(client: SdkClient, req: { vault: Vault }) {
    return (await client.items.list(req.vault.id)).map((i) => ({ id: i.id, title: i.title, category: category(i.category), tags: i.tags }));
  },

  async item(client: SdkClient, req: ItemRequest): Promise<OutItem> {
    return out(await find(client, req.vault, req.item));
  },

  /** Values for `op://` references, one batch; each failure on its own. */
  async resolve(client: SdkClient, req: { references: string[] }) {
    const values: Record<string, string> = {};
    const errors: Record<string, string> = {};
    if (req.references.length === 0) return { values, errors };
    const all = await client.secrets.resolveAll(req.references);
    for (const ref of req.references) {
      const r = all.individualResponses[ref];
      if (r?.content) values[ref] = r.content.secret;
      else errors[ref] = r?.error ? `${r.error.type}: ${r.error.message ?? "didn't resolve"}` : "1Password didn't answer for it";
    }
    return { values, errors };
  },

  /** Create the item, or replace one's value, title, tags and notes. */
  async save(client: SdkClient, req: SaveRequest): Promise<OutItem> {
    const made = content(req);
    if (!req.replace) {
      return out(await client.items.create({ vaultId: req.vault.id, title: req.title, tags: req.tags ?? [], ...made }));
    }
    const old = await client.items.get(req.vault.id, req.replace);
    const replaced = new Set((made.fields ?? []).map((f) => f.id));
    return out(
      await client.items.put({
        ...old,
        title: req.title,
        tags: req.tags ?? old.tags,
        fields: [...old.fields.filter((f) => !replaced.has(f.id)), ...(made.fields ?? [])],
        notes: made.notes ?? old.notes,
      }),
    );
  },
};

export type Operation = keyof typeof operations;

/** Answer one request: a client for its token, the operation, and what went wrong as an `OpError`. */
export async function handle(connect: Connect, op: string, body: unknown): Promise<unknown> {
  if (!Object.hasOwn(operations, op)) throw new OpError("not_found", `no operation ${JSON.stringify(op)}`);
  const req = body as Token;
  if (typeof req?.token !== "string" || req.token.trim() === "") throw new OpError("invalid", "no service account token");
  try {
    const client = await connect(req.token);
    return await (operations[op as Operation] as (c: SdkClient, r: unknown) => Promise<unknown>)(client, req);
  } catch (e) {
    throw classify(e);
  }
}
