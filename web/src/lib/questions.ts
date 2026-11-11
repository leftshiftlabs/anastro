// Answering the agent's questions (§14.6), after T3 Code's pendingUserInput
// (MIT; see THIRD_PARTY_NOTICES.md): a draft per question of the options
// picked and your own answer, and what they come to.

/** What answering a question goes by: its options, and whether it takes more than one. */
export type QuestionItem = { options: { label: string }[]; multi_select: boolean };

/** A question's draft: the labels picked, and your own answer. */
export type Draft = { selected: string[]; custom: string };

const empty: Draft = { selected: [], custom: "" };

/** Pick or unpick an option. One that takes one answer takes this one instead of what was picked or written. */
export function toggle(q: QuestionItem, draft: Draft | undefined, label: string): Draft {
  const d = draft ?? empty;
  if (!q.multi_select) return { selected: [label], custom: "" };
  return { ...d, selected: d.selected.includes(label) ? d.selected.filter((s) => s !== label) : [...d.selected, label] };
}

/** Write your own answer. For one that takes one answer, it stands instead of the option picked. */
export function writeCustom(q: QuestionItem, draft: Draft | undefined, custom: string): Draft {
  const d = draft ?? empty;
  return { selected: q.multi_select || custom.trim() === "" ? d.selected : [], custom };
}

/** What a question's draft answers: the options picked in order, then your own answer; null when nothing yet. */
export function resolve(q: QuestionItem, draft: Draft | undefined): string[] | null {
  const d = draft ?? empty;
  const picked = q.options.map((o) => o.label).filter((l) => d.selected.includes(l));
  const custom = d.custom.trim();
  const answer = q.multi_select ? [...picked, ...(custom ? [custom] : [])] : custom ? [custom] : picked.slice(0, 1);
  return answer.length > 0 ? answer : null;
}

/** Every question's answer, in order; null while one has none. */
export function answersFor(questions: QuestionItem[], drafts: Record<number, Draft>): string[][] | null {
  const out: string[][] = [];
  for (const [i, q] of questions.entries()) {
    const a = resolve(q, drafts[i]);
    if (a === null) return null;
    out.push(a);
  }
  return out;
}
