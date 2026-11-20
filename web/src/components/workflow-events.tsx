import type { BoardColumn } from "@/api/types";
import type { components } from "@/api/cluster";
import { Button } from "@/components/ui/button";
import { Textarea } from "@/components/ui/textarea";

export type WorkflowEvents = components["schemas"]["WorkflowEvents"];
type Action = components["schemas"]["WorkflowAction"];
type Event = keyof WorkflowEvents;
const EVENTS: [Event, string, Action["type"][]][] = [
  ["on_enter", "When a card enters", ["auto_start_agent", "queue_run", "enable_plan_mode", "reset_agent_context", "set_session_mode"]],
  ["on_exit", "When a card leaves", ["disable_plan_mode"]],
  ["on_turn_start", "When a message is sent", ["move_to_next", "move_to_previous", "move_to_step"]],
  ["on_turn_complete", "When the agent finishes", ["move_to_next", "move_to_previous", "move_to_step", "disable_plan_mode"]],
];
const LABELS: Record<Action["type"], string> = {
  auto_start_agent: "Start agent with step prompt",
  queue_run: "Queue an agent turn",
  enable_plan_mode: "Enable plan mode",
  disable_plan_mode: "Disable plan mode",
  reset_agent_context: "Reset agent context",
  set_session_mode: "Set permission mode",
  move_to_next: "Move to next column",
  move_to_previous: "Move to previous column",
  move_to_step: "Move to a column",
};
export const emptyEvents = (): WorkflowEvents => ({ on_enter: [], on_exit: [], on_turn_start: [], on_turn_complete: [] });

export function WorkflowEventsEditor({ value, onChange, columns, column }: {
  value: WorkflowEvents; onChange(value: WorkflowEvents): void; columns: BoardColumn[]; column: string;
}) {
  const targets = columns.filter((c) => c.id !== column);
  function action(type: Action["type"]): Action {
    if (type === "set_session_mode") return { type, mode: "supervised" };
    if (type === "move_to_step") return { type, column: targets[0]?.id ?? "" };
    return { type } as Action;
  }
  const selectClass = "min-w-0 rounded-md border bg-background px-2 py-1.5 text-sm";
  return <div className="flex flex-col gap-4">
    {EVENTS.map(([event, label, types]) => {
      const actions = value[event] ?? [];
      const set = (next: Action[]) => onChange({ ...value, [event]: next });
      const replace = (index: number, next: Action) => set(actions.map((a, i) => i === index ? next : a));
      return <fieldset key={event} className="flex flex-col gap-2 rounded-lg border p-3">
        <legend className="px-1 text-sm font-medium">{label}</legend>
        {actions.length === 0 && <p className="text-xs text-muted-foreground">No action</p>}
        {actions.map((a, i) => <div key={i} className="flex flex-col gap-2">
          <div className="flex gap-2">
            <select aria-label={`${label} action ${i + 1}`} className={`${selectClass} flex-1`} value={a.type} onChange={(e) => replace(i, action(e.target.value as Action["type"]))}>
              {types.filter((t) => t !== "move_to_step" || targets.length).map((t) => <option key={t} value={t}>{LABELS[t]}</option>)}
            </select>
            <Button type="button" variant="ghost" size="sm" aria-label={`Remove ${label.toLowerCase()} action ${i + 1}`} onClick={() => set(actions.filter((_, n) => n !== i))}>Remove</Button>
          </div>
          {a.type === "move_to_step" && <select aria-label={`${label} destination`} className={selectClass} value={a.column} onChange={(e) => replace(i, { ...a, column: e.target.value })}>
            {targets.map((c) => <option key={c.id} value={c.id}>{c.name}</option>)}
          </select>}
          {a.type === "set_session_mode" && <select aria-label="Permission mode" className={selectClass} value={a.mode} onChange={(e) => replace(i, { ...a, mode: e.target.value as "full" | "supervised" })}>
            <option value="supervised">Supervised</option><option value="full">Full access</option>
          </select>}
          {a.type === "queue_run" && <Textarea aria-label="Queued prompt" placeholder="Use the step prompt" rows={3} value={a.prompt ?? ""} onChange={(e) => replace(i, { ...a, prompt: e.target.value || undefined })} />}
        </div>)}
        <Button type="button" size="sm" variant="ghost" className="self-start" disabled={actions.length >= 8} onClick={() => set([...actions, action(types[0])])}>Add action</Button>
      </fieldset>;
    })}
    <p className="text-xs text-muted-foreground">Mode changes and context resets apply at the next turn. Moves respect review gates and dependencies. Each event can start one turn or move once.</p>
  </div>;
}
