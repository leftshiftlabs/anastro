// What a message asks of its model besides the model (§14.6, §17.3): how hard
// it thinks and whether it runs in its fast mode, offered as far as the
// gateway knows the model (`capabilities` in `GET /v1/inference/models`).
import type { InferenceModel, Thread } from "@/api/types";

export type Effort = NonNullable<Thread["effort"]>;
export type Capabilities = {
  context_window: number | null;
  /** Lowest first; `off` among them when thinking can be turned off. */
  efforts: Effort[];
  default_effort: Effort | null;
  thinking_toggle: boolean;
  fast: boolean;
};
/** `effort` null: the model's default. */
export type Traits = { effort: Effort | null; fast: boolean };

export const EFFORT_LABELS: Record<Effort, string> = {
  off: "Off",
  minimal: "Minimal",
  low: "Low",
  medium: "Medium",
  high: "High",
  xhigh: "Extra high",
  max: "Max",
};

/** A thinking toggle's "on". */
export const THINKING_ON: Effort = "medium";

/** The model's, from the models list; any account's, as they're the model's. */
export function capabilitiesOf(models: InferenceModel[] | undefined, model: string | null | undefined): Capabilities | undefined {
  const c = model ? models?.find((m) => m.id === model)?.capabilities : undefined;
  return (
    c && {
      context_window: c.context_window ?? null,
      efforts: c.efforts ?? [],
      default_effort: c.default_effort ?? null,
      thinking_toggle: c.thinking_toggle ?? false,
      fast: c.fast ?? false,
    }
  );
}

/** The effort the next message gets: the one chosen if the model takes it, else its default. */
export function shownEffort(caps: Capabilities | undefined, chosen: Effort | null): Effort | null {
  if (!caps || caps.efforts.length === 0) return null;
  if (chosen && caps.efforts.includes(chosen)) return chosen;
  return caps.default_effort ?? null;
}

/** The effort one step up or down the model's (T3 Code's stepReasoningEffort); none past either end, or without efforts to step through. */
export function stepEffort(caps: Capabilities | undefined, chosen: Effort | null, step: 1 | -1): Effort | null {
  if (!caps || caps.efforts.length < 2) return null;
  const at = caps.efforts.indexOf(shownEffort(caps, chosen) ?? caps.efforts[0]);
  return caps.efforts[at + step] ?? null;
}

/** Whether the picker has anything to offer for the model. */
export function hasTraits(caps: Capabilities | undefined): boolean {
  return !!caps && (caps.efforts.length > 1 || caps.fast);
}

/** The trigger's label, as T3 Code's: the effort, with "Fast" after it when on. */
export function traitsLabel(caps: Capabilities, traits: Traits): string {
  const effort = shownEffort(caps, traits.effort);
  const fast = caps.fast && traits.fast;
  const reasoning =
    caps.efforts.length < 2 || !effort
      ? null
      : caps.thinking_toggle
        ? `Thinking ${effort === "off" ? "Off" : "On"}`
        : EFFORT_LABELS[effort];
  if (reasoning) return fast ? `${reasoning} Fast` : reasoning;
  return fast ? "Fast" : "Normal";
}
