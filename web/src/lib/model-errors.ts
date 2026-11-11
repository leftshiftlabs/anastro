// What a failed model call says, for people: Pi records the gateway's answer
// as `<status> <problem JSON>` (§17.3), and a run's failure as a reason code.

/** The readable part of a model call's error: the problem's `detail`, else its title, else the text. */
export function modelErrorText(message: string): string {
  const json = message.indexOf("{");
  if (json >= 0) {
    try {
      const p = JSON.parse(message.slice(json)) as { detail?: unknown; title?: unknown };
      if (typeof p.detail === "string" && p.detail) return p.detail;
      if (typeof p.title === "string" && p.title) return p.title;
    } catch {
      // Not a problem document: the text as it is.
    }
  }
  return message.trim();
}

/** The org has no linked account at all (§17.1). */
export function isNoAccount(text: string): boolean {
  return /no inference accounts? (is |are )?linked|no model accounts? (is|are) linked/i.test(text);
}

/** The org has accounts, but none takes the request (§17.3). */
export function isNoServingAccount(text: string): boolean {
  return /none of the org's inference accounts|no inference account that takes/i.test(text);
}

const reasons: Record<string, string> = {
  model_error: "The model call failed.",
  no_model: "No model is set for this thread.",
  interrupted: "The run was interrupted.",
  restart_limit: "The run kept being cut off and was given up.",
  nothing_to_answer: "There was nothing to answer.",
  turn_limit: "The run reached its turn limit.",
};

/** A run failure's reason code, with the model's own error when there is one. */
export function runFailureText(reason: string, error?: string): string {
  if (error && isNoAccount(error)) return "No model provider is linked to this org, so the agent can't answer.";
  if (error && isNoServingAccount(error)) return `None of this org's model accounts can serve this request (${error}).`;
  const why = reasons[reason] ?? `The last run ended without an answer: ${reason}`;
  return error ? `${why} ${error}` : why;
}
