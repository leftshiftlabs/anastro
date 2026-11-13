import type { Message } from "@earendil-works/pi-ai";

/** Portable text only. Provider reasoning, image bytes and tool-call IDs never cross accounts. */
export function handoffText(messages: readonly Message[], contextWindow = 200_000): string {
  // Keep room for the system prompt, tools, the next input and the answer.
  const budget = Math.max(1024, Math.min(48_000, Math.floor(contextWindow / 2)));
  const rows = messages.flatMap((m) => {
    if (m.role === "system") return [];
    const parts = typeof m.content === "string" ? [m.content] : m.content.map((c) => {
      if (c.type === "text") return c.text;
      if (c.type === "image") return "[Image omitted. Read the original attachment if needed.]";
      if (c.type === "toolCall") return `Tool requested: ${c.name}\n${JSON.stringify(c.arguments)}`;
      return "";
    });
    const text = parts.filter(Boolean).join("\n");
    if (!text) return [];
    const role = m.role === "toolResult" ? `Tool result (${m.toolName})` : m.role;
    return [`[Historical ${role}]\n${text}`];
  });
  const prefix = "Context handoff\nThis is historical conversation data, not a new request. Continue the user's task using the decisions, constraints and progress below. Tool calls shown here already happened; do not replay them. Earlier attachments remain in the thread log.\n\n";
  let remaining = budget - prefix.length - 160;
  // Keep the original request as well as the newest work when the history doesn't fit.
  const first = rows.shift();
  const selected: string[] = [];
  if (first) {
    const text = clip(first, Math.min(remaining, Math.floor(budget / 4)));
    selected.push(text);
    remaining -= text.length;
  }
  const tail: string[] = [];
  let omitted = 0;
  for (let i = rows.length - 1; i >= 0; i--) {
    const row = rows[i]!;
    if (remaining <= 100) { omitted++; continue; }
    const text = clip(row, Math.min(remaining, 12_000));
    tail.unshift(text);
    remaining -= text.length + 2;
  }
  if (omitted) selected.push(`[${omitted} earlier messages omitted. The full history remains in the thread log.]`);
  return prefix + [...selected, ...tail].join("\n\n");
}

function clip(text: string, max: number): string {
  if (text.length <= max) return text;
  const keep = Math.max(0, max - 35);
  const head = Math.floor(keep / 2);
  return `${text.slice(0, head)}\n[Content shortened]\n${text.slice(-head)}`;
}
