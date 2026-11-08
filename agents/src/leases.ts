// Postgres leases on Pi sessions (§14.9): one sidecar drives a session at a
// time, and any sidecar takes over a session whose holder stopped renewing
// (§14.10). Storage commits check the lease (`PostgresStorage`), so a holder
// that lost it can't write.
import type { Sql } from "./db";
import type { Fence } from "./storage";

export const LEASE_TTL_MS = 20_000;

/** Take the session's lease if it is free, expired, or already ours. A new holder bumps the epoch. */
export async function claim(sql: Sql, session: string, holder: string, ttlMs = LEASE_TTL_MS): Promise<Fence | undefined> {
  const rows = await sql<{ epoch: number }[]>`
    insert into pi.leases (session_id, holder, epoch, expires_at)
    values (${session}, ${holder}, 1, now() + ${ttlMs} * interval '1 millisecond')
    on conflict (session_id) do update
      set holder = excluded.holder,
          epoch = case when pi.leases.holder = excluded.holder then pi.leases.epoch else pi.leases.epoch + 1 end,
          expires_at = excluded.expires_at
      where pi.leases.expires_at < now() or pi.leases.holder = excluded.holder
    returning epoch`;
  const row = rows[0];
  return row === undefined ? undefined : { holder, epoch: Number(row.epoch) };
}

/** Extend a lease we hold. False once someone else has it. */
export async function renew(sql: Sql, session: string, fence: Fence, ttlMs = LEASE_TTL_MS): Promise<boolean> {
  const rows = await sql`
    update pi.leases set expires_at = now() + ${ttlMs} * interval '1 millisecond'
    where session_id = ${session} and holder = ${fence.holder} and epoch = ${fence.epoch} and expires_at > now()
    returning 1`;
  return rows.length > 0;
}

export async function release(sql: Sql, session: string, fence: Fence): Promise<void> {
  await sql`delete from pi.leases where session_id = ${session} and holder = ${fence.holder} and epoch = ${fence.epoch}`;
}

/** Who holds the session now, if anyone. */
export async function holder(sql: Sql, session: string): Promise<string | undefined> {
  const rows = await sql<{ holder: string }[]>`
    select holder from pi.leases where session_id = ${session} and expires_at > now()`;
  return rows[0]?.holder;
}

/** Sessions with unfinished work and no live lease: what a crashed sidecar left (§14.10). */
export async function orphaned(sql: Sql, limit = 16): Promise<string[]> {
  const rows = await sql<{ id: string }[]>`
    select s.id from pi.sessions s
    left join pi.leases l on l.session_id = s.id
    where (l.session_id is null or l.expires_at < now())
      and exists (select 1 from pi.tasks t where t.session_id = s.id and t.status <> 'terminal')
    limit ${limit}`;
  return rows.map((r) => r.id);
}
