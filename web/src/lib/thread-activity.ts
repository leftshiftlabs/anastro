// T3 Code's thread activity announcements (MIT; see THIRD_PARTY_NOTICES.md):
// chat/threadActivityAnnouncement.ts. What a screen reader hears when the open
// thread's work changes state.

/** Where the open thread is: working, waiting on you (an approval or a question), or settled. */
export type Activity = {
  status: "working" | "approval" | "input" | "idle" | "failed" | "paused";
  /** The approval or question waiting, when one is. */
  request: string | null;
  /** The last answer was stopped (by you, or a steer that interrupted it). */
  stopped: boolean;
};

/** Background threads' notifications say these too (T3 Code's THREAD_STATUS_TEXT). */
export const STATUS_TEXT = { approval: "Needs approval", input: "Needs your input", done: "Done", failed: "Failed", stopped: "Stopped" } as const;

/**
 * What to say for a change, if anything: a new approval or question, or how
 * the work ended. The first state seen is the baseline, so opening a thread
 * says nothing of what already happened.
 */
export function announcement(previous: Activity | null, next: Activity): string | null {
  if (previous === null) return null;
  if (next.status === "approval" && next.request !== previous.request) return STATUS_TEXT.approval;
  if (next.status === "input" && next.request !== previous.request) return STATUS_TEXT.input;
  if (next.status === "paused" && previous.status !== "paused") return "Paused for usage limit";
  if (previous.status === next.status || previous.status === "idle" || previous.status === "failed" || previous.status === "paused") return null;
  if (next.status === "failed") return STATUS_TEXT.failed;
  if (next.status === "idle") return next.stopped ? STATUS_TEXT.stopped : STATUS_TEXT.done;
  return null;
}
