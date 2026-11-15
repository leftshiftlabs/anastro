// T3 Code's optimistic user messages (MIT; see THIRD_PARTY_NOTICES.md):
// chat/optimisticUserMessages.ts. A message you send shows at once, until the
// log has it.
import type { DraftFile } from "./drafts";
import { bursts, type Row } from "./turns";

type UserRow = Extract<Row, { kind: "user" }>;

/**
 * A message sent and not yet in the log: its row, the newest entry when it was sent, and the rows the
 * timeline had then (a row keeps its ID from streaming to logged), after which it shows.
 */
export type Sent = { id: string; after: number; seen?: ReadonlySet<string>; row: UserRow };

const IMAGE = /^image\/(?:png|jpeg|gif|webp)$/;

function decode(data: string): string {
  try {
    return new TextDecoder().decode(Uint8Array.from(atob(data), (c) => c.charCodeAt(0)));
  } catch {
    return "";
  }
}

/** The row a message shows as before the log has it; a steer waits to be read. */
export function sent(id: string, after: number, m: { text: string; attachments: DraftFile[]; steer: boolean; seen?: readonly Row[] }, at = Date.now()): Sent {
  const images = m.attachments.filter((a) => IMAGE.test(a.media_type)).map((a) => `data:${a.media_type};base64,${a.data}`);
  const files = m.attachments.filter((a) => !IMAGE.test(a.media_type)).map((a) => ({ name: a.name, text: decode(a.data) }));
  return {
    id,
    after,
    ...(m.seen ? { seen: new Set(m.seen.map((r) => r.id)) } : {}),
    row: { kind: "user", id: `sent-${id}`, entry: -1, text: m.text, images, files, at, pending: true, ...(m.steer ? { steer: "steer" as const } : {}) },
  };
}

/** The messages sent the log doesn't have yet: none of yours after it was sent says the same. */
export function unacknowledged(rows: readonly Row[], messages: readonly Sent[]): Sent[] {
  return messages.filter((s) => !rows.some((r) => r.kind === "user" && r.entry > s.after && r.text === s.row.text));
}

/**
 * The timeline with the messages it doesn't have yet where they were sent, after the rows it had then
 * (T3 Code's anchored messages): a steer keeps its place while the agent works on, until the log has it.
 */
export function withSent(rows: Row[], messages: readonly Sent[]): Row[] {
  if (!messages.length) return rows;
  const out = [...rows];
  for (const s of messages) {
    const last = s.seen ? out.findLastIndex((r) => s.seen!.has(r.id)) : -1;
    if (last === -1) out.push(s.row);
    else out.splice(last + 1, 0, s.row);
  }
  return bursts(out);
}
