import { useEffect, useId, useState } from "react";
import { create } from "zustand";
import { registerSensitiveStateCleanup } from "@/lib/account-generation";
import { type CustomSnooze, customSnooze, localDate, localTime } from "@/lib/thread-list";
import { Button } from "./ui/button";
import { Dialog, DialogDescription, DialogFooter, DialogHeader, DialogPanel, DialogPopup, DialogTitle } from "./ui/dialog";
import { Input } from "./ui/input";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "./ui/select";
import { Toggle, ToggleGroup } from "./ui/toggle-group";

type Request = { resolve(until: string | null): void };
const useRequest = create<{ request: Request | null }>(() => ({ request: null }));

/** Ask when to snooze until (T3 Code's custom snooze): an RFC 3339 time, or null if cancelled. */
export function requestCustomSnooze(): Promise<string | null> {
  useRequest.getState().request?.resolve(null);
  return new Promise((resolve) => useRequest.setState({ request: { resolve } }));
}

function finish(until: string | null) {
  const request = useRequest.getState().request;
  useRequest.setState({ request: null });
  request?.resolve(until);
}

registerSensitiveStateCleanup(() => finish(null));

export function CustomSnoozeHost() {
  const request = useRequest((s) => s.request);
  useEffect(() => () => finish(null), []);
  return request ? <CustomSnoozeDialog /> : null;
}

const UNITS = { minutes: "Minutes", hours: "Hours", days: "Days" } as const;

function CustomSnoozeDialog() {
  const id = useId();
  const [initial] = useState(() => new Date(Date.now() + 3_600_000));
  const [mode, setMode] = useState<CustomSnooze["mode"]>("date");
  const [date, setDate] = useState(localDate(initial));
  const [time, setTime] = useState(localTime(initial));
  const [amount, setAmount] = useState("2");
  const [unit, setUnit] = useState<"minutes" | "hours" | "days">("hours");
  const [error, setError] = useState<string | null>(null);
  const input: CustomSnooze = mode === "date" ? { mode, date, time } : { mode, amount, unit };
  return (
    <Dialog open onOpenChange={(open) => !open && finish(null)}>
      <DialogPopup className="sm:max-w-md">
        <form
          className="flex min-h-0 flex-col"
          onSubmit={(e) => {
            e.preventDefault();
            const until = customSnooze(input, new Date());
            if (!until) {
              setError(mode === "date" ? "Choose a valid date and time in the future." : "Enter a positive duration.");
              return;
            }
            finish(until);
          }}
        >
          <DialogHeader>
            <DialogTitle>Custom snooze</DialogTitle>
            <DialogDescription>Choose when snoozed threads return to your list.</DialogDescription>
          </DialogHeader>
          <DialogPanel>
            <div className="flex flex-col gap-4">
              <ToggleGroup
                aria-label="Schedule type"
                className="w-full *:flex-1"
                value={[mode]}
                onValueChange={(next) => {
                  const v = next[0];
                  if (v === "date" || v === "duration") setMode(v);
                  setError(null);
                }}
              >
                <Toggle value="date">Date and time</Toggle>
                <Toggle value="duration">Duration</Toggle>
              </ToggleGroup>
              {mode === "date" ? (
                <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                  <label className="flex min-w-0 flex-col gap-2 text-sm font-medium" htmlFor={`${id}-date`}>
                    Date
                    <Input
                      id={`${id}-date`}
                      type="date"
                      required
                      min={localDate(new Date())}
                      value={date}
                      onChange={(e) => {
                        setDate(e.target.value);
                        setError(null);
                      }}
                    />
                  </label>
                  <label className="flex min-w-0 flex-col gap-2 text-sm font-medium" htmlFor={`${id}-time`}>
                    Time
                    <Input
                      id={`${id}-time`}
                      type="time"
                      required
                      value={time}
                      onChange={(e) => {
                        setTime(e.target.value);
                        setError(null);
                      }}
                    />
                  </label>
                </div>
              ) : (
                <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                  <label className="flex min-w-0 flex-col gap-2 text-sm font-medium" htmlFor={`${id}-amount`}>
                    Snooze for
                    <Input
                      id={`${id}-amount`}
                      type="number"
                      min={0}
                      step="any"
                      required
                      value={amount}
                      onChange={(e) => {
                        setAmount(e.target.value);
                        setError(null);
                      }}
                    />
                  </label>
                  <div className="flex min-w-0 flex-col gap-2 text-sm font-medium">
                    <span id={`${id}-unit`}>Unit</span>
                    <Select
                      value={unit}
                      items={UNITS}
                      onValueChange={(v) => {
                        if (v === "minutes" || v === "hours" || v === "days") setUnit(v);
                        setError(null);
                      }}
                    >
                      <SelectTrigger aria-labelledby={`${id}-unit`} className="min-w-0">
                        <SelectValue />
                      </SelectTrigger>
                      <SelectPopup>
                        {Object.entries(UNITS).map(([v, label]) => (
                          <SelectItem key={v} value={v}>
                            {label}
                          </SelectItem>
                        ))}
                      </SelectPopup>
                    </Select>
                  </div>
                </div>
              )}
              {error && (
                <p role="alert" className="text-sm text-destructive-foreground">
                  {error}
                </p>
              )}
            </div>
          </DialogPanel>
          <DialogFooter>
            <Button type="button" variant="outline" onClick={() => finish(null)}>
              Cancel
            </Button>
            <Button type="submit">Snooze</Button>
          </DialogFooter>
        </form>
      </DialogPopup>
    </Dialog>
  );
}
