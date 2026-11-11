// T3 Code's prompt links (MIT; see THIRD_PARTY_NOTICES.md): packages/shared/src/promptLinks.ts.
// `/new?prompt=…` opens a new thread with the prompt in its composer, in the
// project the link names (`&project=…`) if you have it.

/** The longest prompt a link carries (T3 Code's PROMPT_LINK_MAX_PROMPT_LENGTH). */
export const PROMPT_LINK_MAX = 8_000;

// Hidden characters let models read instructions invisible to the person reviewing the prompt.
const HIDDEN =
  /[\u0000-\u0008\u000B\u000C\u000E-\u001F\u007F-\u009F\u00AD\u034F\u061C\u115F\u1160\u17B4\u17B5\u180B-\u180F\u200B\u200C\u200E\u200F\u202A-\u202E\u2060-\u206F\u3164\uFE00-\uFE0D\uFEFF\uFFA0\uFFF0-\uFFFB\u{1BCA0}-\u{1BCA3}\u{1D173}-\u{1D17A}\u{E0000}-\u{E0FFF}]/gu;
const isEmojiPart = (c: number | undefined) => c !== undefined && ((c >= 0x1f000 && c <= 0x1faff) || (c >= 0x2190 && c <= 0x2bff) || c === 0xfe0f);

/** A linked prompt without the characters it could hide instructions in, and how many it had. */
export function sanitizePrompt(raw: string): { text: string; hidden: number } {
  let hidden = 0;
  const visible = Array.from(
    raw.replace(/\r\n?|[\u2028\u2029]/g, "\n").replace(HIDDEN, () => {
      hidden++;
      return "";
    }),
  );
  // A zero-width joiner stays only inside an emoji.
  const text = visible
    .filter((c, i) => {
      if (c !== "\u200D") return true;
      const kept = isEmojiPart(visible[i - 1]?.codePointAt(0)) && isEmojiPart(visible[i + 1]?.codePointAt(0));
      if (!kept) hidden++;
      return kept;
    })
    .join("");
  return { text: text.trim(), hidden };
}

export type PromptLink = { prompt: string; hidden: number; project: string | null };

/** What a `/new` link's query asks for, or why it can't be opened (T3 Code's parseNewThreadLink). */
export function parsePromptLink(search: string): { ok: true; link: PromptLink } | { ok: false; error: string } {
  const params = new URLSearchParams(search);
  const raw = params.get("prompt");
  if (raw === null) return { ok: false, error: "This link has no prompt." };
  if (raw.length > PROMPT_LINK_MAX)
    return { ok: false, error: `This prompt is longer than ${PROMPT_LINK_MAX.toLocaleString("en-US")} characters, so it wasn't opened.` };
  const { text, hidden } = sanitizePrompt(raw);
  if (!text && hidden > 0) return { ok: false, error: "This prompt had only hidden characters, so it may be malicious. It wasn't opened." };
  if (!text) return { ok: false, error: "This link has no prompt." };
  return { ok: true, link: { prompt: text, hidden, project: params.get("project")?.trim() || null } };
}

/** A link that opens a new thread with `prompt` in its composer; none for an empty or too long one (T3 Code's promptLinkFor). */
export function promptLink(origin: string, prompt: string, project?: string): string | null {
  const trimmed = prompt.trim();
  if (!trimmed || trimmed.length > PROMPT_LINK_MAX) return null;
  const url = new URL("/new", origin);
  url.searchParams.set("prompt", trimmed);
  if (project) url.searchParams.set("project", project);
  return url.toString();
}
