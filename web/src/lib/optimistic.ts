// T3 Code's optimistic user messages (MIT; see THIRD_PARTY_NOTICES.md):
// chat/optimisticUserMessages.ts. A message you send shows at once, until the
// log has it.
import type { DraftFile } from "./drafts";
import { bursts, type Row } from "./turns";

type UserRow = Extract<Row, { kind: "user" }>;

/** A message sent and not yet in the log: its row, and the newest entry when it was sent. */
export type Sent = { id: string; after: number; row: UserRow };

const IMAGE = /^image\/(?:png|jpeg|gif|webp)$/;

function decode(data: string): string {
  try {
    return new TextDecoder().decode(Uint8Array.from(atob(data), (c) => c.charCodeAt(0)));
  } catch {
    return "";
  }
}

/** The row a message shows as before the log has it; a steer waits to be read. */
export function sent(id: string, after: number, m: { text: string; attachments: DraftFile[]; steer: boolean }, at = Date.now()): Sent {
  const images = m.attachments.filter((a) => IMAGE.test(a.media_type)).map((a) => `data:${a.media_type};base64,${a.data}`);
  const files = m.attachments.filter((a) => !IMAGE.test(a.media_type)).map((a) => ({ name: a.name, text: decode(a.data) }));
  return {
    id,
    after,
    row: { kind: "user", id: `sent-${id}`, entry: -1, text: m.text, images, files, at, pending: true, ...(m.steer ? { steer: "steer" as const } : {}) },
  };
}

/** The messages sent the log doesn't have yet: none of yours after it was sent says the same. */
export function unacknowledged(rows: readonly Row[], messages: readonly Sent[]): Sent[] {
  return messages.filter((s) => !rows.some((r) => r.kind === "user" && r.entry > s.after && r.text === s.row.text));
}

/** The timeline with the messages it doesn't have yet at its end. */
export function withSent(rows: Row[], messages: readonly Sent[]): Row[] {
  return messages.length ? bursts([...rows, ...messages.map((s) => s.row)]) : rows;
}
