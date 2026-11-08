import { BACKGROUND_CONTEXT } from "@earendil-works/chord/context";
import { registerStorageConformance } from "@earendil-works/pi-durable/testing";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import type { Sql } from "./db";
import { claim } from "./leases";
import { LeaseLost, PostgresStorage } from "./storage";
import { DATABASE_URL, type Scratch, scratchDatabase } from "./testing/pg";

describe.skipIf(DATABASE_URL === undefined)("PostgresStorage", () => {
  let db: Scratch;
  beforeAll(async () => {
    db = await scratchDatabase();
  });
  afterAll(async () => {
    await db?.drop();
  });

  const open = async (sql: Sql) => {
    const session = crypto.randomUUID();
    await sql`insert into pi.sessions (id) values (${session})`;
    const lease = await claim(sql, session, "test");
    return PostgresStorage.open(sql, session, lease!);
  };

  registerStorageConformance({ describe, expect, it }, "conformance", async (use) => {
    const storage = await open(db.sql);
    try {
      await use(storage);
    } finally {
      await storage.close(BACKGROUND_CONTEXT);
    }
  });

  it("refuses commits once the lease is gone", async () => {
    const storage = await open(db.sql);
    await db.sql`update pi.leases set expires_at = now() - interval '1 second' where session_id = ${storage.session}`;
    await claim(db.sql, storage.session, "someone else");
    const id = await storage.mintId();
    const write = { type: "conversation", value: { id } } as never;
    await expect(storage.commit([[write]], () => {}, BACKGROUND_CONTEXT)).rejects.toBeInstanceOf(LeaseLost);
  });

  it("keeps sessions apart", async () => {
    const a = await open(db.sql);
    const b = await open(db.sql);
    const id = await a.mintId();
    await a.commit([[{ type: "conversation", value: { id } } as never]], () => {}, BACKGROUND_CONTEXT);
    expect(await a.conversation(id as never, BACKGROUND_CONTEXT)).toBeDefined();
    expect(await b.conversation(id as never, BACKGROUND_CONTEXT)).toBeUndefined();
  });
});
