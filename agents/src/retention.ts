// Retention is fenced by the session lease alongside ordinary Pi writes.
// A fork retains its parent only through the entry it inherited.
import type { Executor, Sql } from "./db";

export async function pruneRetention(sql: Sql, session: string, holder: string, epoch: number, retentionMs: number) {
  if (!Number.isSafeInteger(retentionMs) || retentionMs < 0) throw new Error("invalid rollback retention");
  await sql.begin(async (tx) => {
    const held = await tx`select 1 from pi.leases where session_id = ${session} and holder = ${holder} and epoch = ${epoch} and expires_at > now() for update`;
    if (!held.length) return;
    // Removing the selector makes a branch unavailable to rollback before its exclusive history is collected.
    await tx`delete from pi.branches b using pi.threads t where t.thread_id = b.thread_id and t.session_id = ${session}
      and b.created_at < now() - ${retentionMs} * interval '1 millisecond'`;
    await collect(tx, session);
    await tx`delete from pi.commands where session_id = ${session} and done_at < now() - interval '1 day'`;
  });
}

async function collect(tx: Executor, session: string) {
  // UNION bounds terminate even for a malformed cycle. Owned conversations of a live task are retained too.
  await tx`create temporary table if not exists retained_pi_conversations (id bigint primary key, cutoff bigint) on commit drop`;
  await tx`insert into retained_pi_conversations
    with recursive roots(id, cutoff) as (
      select conversation_id, 9223372036854775807::bigint from pi.threads where session_id=${session}
      union select b.conversation_id, 9223372036854775807::bigint from pi.branches b join pi.threads t on t.thread_id=b.thread_id where t.session_id=${session}
      union select conversation_id, 9223372036854775807::bigint from pi.tasks where session_id=${session} and status <> 'terminal'
    ), reachable(id, cutoff) as (
      select id, cutoff from roots
      union
      select c.id, case when c.id=(current.record::jsonb #>> '{parent,conversationId}')::bigint
        then least(r.cutoff,(current.record::jsonb #>> '{parent,at}')::bigint)
        else 9223372036854775807::bigint end
      from reachable r join pi.conversations current on current.session_id=${session} and current.id=r.id
      join pi.conversations c on c.session_id=${session} and
        (c.id=(current.record::jsonb #>> '{parent,conversationId}')::bigint
          or (c.owner_conversation_id=r.id and c.owner_task_id<=r.cutoff))
    ) select id,max(cutoff) from reachable group by id`;
  await tx`delete from threads.checkpoint_links l using pi.threads t where t.thread_id=l.thread_id and t.session_id=${session}
    and not exists(select from retained_pi_conversations r where r.id=l.conversation_id and l.entry_id<=r.cutoff)`;
  // Only whole unreachable conversations are removed. A retained fork's parent is never deleted underneath it.
  for (const table of ["entries", "tasks", "submissions"] as const) {
    await tx.unsafe(`delete from pi.${table} where session_id=$1 and conversation_id not in (select id from retained_pi_conversations)`, [session]);
  }
  await tx`delete from pi.documents where session_id=${session} and scope_kind='conversation' and owner_id not in (select id from retained_pi_conversations)`;
  await tx`delete from pi.documents d where d.session_id=${session} and d.scope_kind='task'
    and not exists(select from pi.tasks t where t.session_id=d.session_id and t.id=d.owner_id)`;
  await tx`delete from pi.conversations where session_id=${session} and id not in (select id from retained_pi_conversations)`;
  await tx`delete from pi.record_ids r where r.session_id=${session} and
    not exists(select from pi.conversations c where c.session_id=r.session_id and c.id=r.id) and
    not exists(select from pi.entries e where e.session_id=r.session_id and e.id=r.id) and
    not exists(select from pi.tasks t where t.session_id=r.session_id and t.id=r.id) and
    not exists(select from pi.submissions s where s.session_id=r.session_id and s.id=r.id) and
    not exists(select from pi.documents d where d.session_id=r.session_id and d.id=r.id)`;
}
