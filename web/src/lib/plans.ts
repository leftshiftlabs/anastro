// Plan mode in the UI (§14.11), after T3 Code's proposedPlan helpers (MIT; see
// THIRD_PARTY_NOTICES.md): a plan's title, file name and preview, the composer's
// `/plan` and `/default`, and a task list's progress.
import type { ThreadDetail } from "@/api/types";

export type InteractionMode = ThreadDetail["thread"]["interaction_mode"];

export type TodoStep = { step: string; status: "pending" | "in_progress" | "completed" };

/** A plan's title: its first heading. */
export function planTitle(markdown: string): string | null {
  for (const line of markdown.split(/\r?\n/)) {
    const m = /^\s*#{1,6}\s+(.+?)\s*#*\s*$/.exec(line);
    if (m) return m[1];
  }
  return null;
}

/** The plan without its title, which the card shows above it. */
export function planBody(markdown: string): string {
  const lines = markdown.split(/\r?\n/);
  const at = lines.findIndex((l) => /^\s*#{1,6}\s+\S/.test(l));
  if (at < 0 || lines.slice(0, at).some((l) => l.trim())) return markdown;
  return lines.slice(at + 1).join("\n").replace(/^\s*\n/, "");
}

/** `fix-the-flaky-test.md`, from its title (T3 Code's buildProposedPlanMarkdownFilename). */
export function planFilename(markdown: string): string {
  const slug = (planTitle(markdown) ?? "plan")
    .toLowerCase()
    .replace(/[`'".,!?()[\]{}]+/g, "")
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "");
  return `${slug || "plan"}.md`;
}

/** The plan as a file: ending in one newline. */
export const planFile = (markdown: string) => `${markdown.trimEnd()}\n`;

/** A long plan collapses (T3 Code's: over 900 characters or 20 lines). */
export const collapsible = (markdown: string) => markdown.length > 900 || markdown.split("\n").length > 20;

/** Its first `maxLines` lines with text, and "..." when there's more (T3 Code's collapsed preview). */
export function planPreview(markdown: string, maxLines = 10): string {
  const out: string[] = [];
  let shown = 0;
  let more = false;
  for (const line of markdown.trimEnd().split(/\r?\n/)) {
    if (line.trim() && shown >= maxLines) {
      more = true;
      break;
    }
    out.push(line.trimEnd());
    if (line.trim()) shown++;
  }
  while (out.length && !out.at(-1)!.trim()) out.pop();
  if (more) out.push("", "...");
  return out.join("\n");
}

/** A message that is only `/plan` or `/default` switches the mode instead of being sent (T3 Code's slash commands). */
export function modeCommand(text: string): InteractionMode | null {
  const t = text.trim();
  return t === "/plan" ? "plan" : t === "/default" ? "build" : null;
}

/** "3 of 5 complete" and the step being worked on: the one in progress, else the next pending one, else the last. */
export function progress(steps: readonly TodoStep[]): { done: number; total: number; current: string } {
  const done = steps.filter((s) => s.status === "completed").length;
  const current = steps.find((s) => s.status === "in_progress") ?? steps.find((s) => s.status === "pending") ?? steps.at(-1);
  return { done, total: steps.length, current: current?.step ?? "" };
}

/** A path in the workspace to save a plan to: relative, without `..`. */
export function workspacePath(path: string): string | null {
  const p = path.trim().replace(/^\.\/+/, "");
  if (!p || p.startsWith("/") || p.endsWith("/") || p.split("/").some((s) => s === "..")) return null;
  return p;
}

const quote = (s: string) => `'${s.replace(/'/g, `'\\''`)}'`;

/** The command that writes `contents` to `path` under the workspace, through a machine's bash (§14.4). */
export function saveCommand(path: string, contents: string): string {
  let binary = "";
  for (const b of new TextEncoder().encode(contents)) binary += String.fromCharCode(b);
  const q = quote(path);
  return `mkdir -p -- "$(dirname -- ${q})" && printf %s ${quote(btoa(binary))} | base64 -d > ${q}`;
}

/** Download the plan as a markdown file. */
export function downloadPlan(filename: string, contents: string) {
  const url = URL.createObjectURL(new Blob([contents], { type: "text/markdown;charset=utf-8" }));
  const a = document.createElement("a");
  a.href = url;
  a.download = filename;
  a.click();
  setTimeout(() => URL.revokeObjectURL(url), 0);
}
