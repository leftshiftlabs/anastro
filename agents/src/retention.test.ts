import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { DATABASE_URL, scratchDatabase, type Scratch } from "./testing/pg";
import { pruneRetention } from "./retention";
import { claim } from "./leases";

describe.skipIf(DATABASE_URL === undefined)("rollback retention", () => {
  let db: Scratch;
  beforeAll(async () => { db = await scratchDatabase(); });
  afterAll(async () => { await db?.drop(); });
  it("keeps a surviving fork's ancestors and collects only abandoned conversations", async () => {
    const session=crypto.randomUUID(), thread=crypto.randomUUID(), project=crypto.randomUUID();
    await db.sql`insert into pi.sessions(id) values(${session})`;
    const fence=(await claim(db.sql, session, "retention-test"))!;
    for(const [id,parent] of [[1,null],[2,1],[3,null]] as const){
      const record={id,...(parent?{parent:{conversationId:parent,at:5}}:{})};
      await db.sql`insert into pi.conversations(session_id,id,record) values(${session},${id},${JSON.stringify(record)})`;
    }
    await db.sql`insert into pi.threads(thread_id,session_id,conversation_id,project_id,access) values(${thread},${session},2,${project},'full')`;
    await db.sql`insert into pi.branches(thread_id,conversation_id,left_at_entry,created_at) values(${thread},3,9,now()-interval '2 days')`;
    await pruneRetention(db.sql,session,"other-holder",fence.epoch,0);
    expect((await db.sql`select id from pi.conversations where session_id=${session}`).length).toBe(3);
    await pruneRetention(db.sql,session,"retention-test",fence.epoch,86400_000);
    expect((await db.sql<{id:number}[]>`select id from pi.conversations where session_id=${session} order by id`).map(r=>r.id)).toEqual([1,2]);
    expect(await db.sql`select * from pi.branches where thread_id=${thread}`).toHaveLength(0);
  });
});
