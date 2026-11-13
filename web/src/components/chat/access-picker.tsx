// T3 Code's runtime mode select (MIT; see THIRD_PARTY_NOTICES.md):
// ChatComposer's ComposerFooterModeControls and runtimeModeConfig, with the
// two modes a thread has (§15.3).
import { ChevronDownIcon, LockIcon, LockOpenIcon, type LucideIcon } from "lucide-react";
import { useEffect, useState } from "react";
import type { Thread } from "@/api/types";
import { matches } from "@/lib/keybindings";
import { MOD, SHIFT } from "@/lib/shortcuts";
import { Select, SelectItem, SelectPopup, SelectTrigger } from "../ui/select";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";

export type Access = Thread["access"];

export const ACCESS_MODES: Record<Access, { label: string; description: string; icon: LucideIcon }> = {
  supervised: { label: "Supervised", description: "Ask before commands and machine changes.", icon: LockIcon },
  full: { label: "Full access", description: "Allow commands and machine changes without prompts.", icon: LockOpenIcon },
};

export const ACCESS_SHORTCUT = `${MOD}${SHIFT}A`;

/** What the thread may do without asking; ⌘⇧A opens it (T3 Code's composer.mode). */
export function AccessPicker({ access, onAccess }: { access: Access; onAccess(access: Access): void }) {
  const [open, setOpen] = useState(false);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.repeat || !matches("composer.mode", e)) return;
      if (e.target instanceof Element && e.target.closest("[data-terminal-id], [data-command-palette]")) return;
      e.preventDefault();
      setOpen((o) => !o);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);
  const current = ACCESS_MODES[access];
  const Icon = current.icon;
  return (
    <Tooltip>
      <Select open={open} onOpenChange={setOpen} value={access} onValueChange={(v) => v && onAccess(v as Access)}>
        <TooltipTrigger
          render={
            <SelectTrigger
              aria-label="Access mode"
              variant="ghost"
              size="compact"
              icon={<ChevronDownIcon className="size-3 opacity-70" />}
              className="gap-1.5 rounded-(--control-radius) px-2 text-sm text-muted-foreground data-popup-open:bg-accent data-popup-open:text-foreground"
            />
          }
        >
          <Icon className="size-3.5" />
          <span className="truncate">{current.label}</span>
        </TooltipTrigger>
        <SelectPopup side="top" alignItemWithTrigger={false} matchTriggerWidth={false}>
          {(Object.keys(ACCESS_MODES) as Access[]).map((mode) => {
            const option = ACCESS_MODES[mode];
            const OptionIcon = option.icon;
            return (
              <SelectItem key={mode} value={mode} hideIndicator className="min-w-64">
                <div className="grid min-w-0 flex-1 gap-0.5">
                  <span className="inline-flex items-center gap-1.5 font-medium text-foreground">
                    <OptionIcon className="size-3.5 shrink-0 text-muted-foreground" />
                    {option.label}
                  </span>
                  <span className="text-xs leading-4 text-muted-foreground">{option.description}</span>
                </div>
              </SelectItem>
            );
          })}
        </SelectPopup>
      </Select>
      <TooltipPopup side="top">
        {current.description} ({ACCESS_SHORTCUT})
      </TooltipPopup>
    </Tooltip>
  );
}
