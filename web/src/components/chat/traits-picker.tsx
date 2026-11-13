// T3 Code's traits picker (MIT; see THIRD_PARTY_NOTICES.md): TraitsPicker and
// TraitsMenuContent, with the effort and fast mode the gateway knows a model
// takes (§17.3).
import { useQuery } from "@tanstack/react-query";
import { BrainIcon, ChevronDownIcon } from "lucide-react";
import { useEffect, useState } from "react";
import { capabilitiesOf, EFFORT_LABELS, type Effort, hasTraits, shownEffort, THINKING_ON, type Traits, traitsLabel } from "@/lib/traits";
import { matches } from "@/lib/keybindings";
import { useSettings } from "@/lib/settings";
import { MOD, SHIFT } from "@/lib/shortcuts";
import { EffortGlyph, effortGlyph } from "../effort-glyph";
import { Badge } from "../ui/badge";
import { Menu, MenuGroup, MenuGroupLabel, MenuPopup, MenuRadioGroup, MenuRadioItem, MenuSeparator, MenuTrigger } from "../ui/menu";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";
import { modelsQuery } from "./model-picker";

export const TRAITS_SHORTCUT = `${MOD}${SHIFT}E`;
/** The composer's effort steps (T3 Code's composer.increaseEffort and decreaseEffort). */
export const EFFORT_STEP_SHORTCUTS = `${MOD}${SHIFT}. and ${MOD}${SHIFT},`;

/**
 * How hard the model thinks and whether it runs fast, next to the model
 * picker; ⌘⇧E opens it (T3 Code's composer.effort). Only what the model
 * takes is offered, and nothing shows for a model the gateway doesn't know.
 */
export function TraitsPicker({
  model,
  traits,
  onTraits,
  open: openProp,
  onOpenChange,
}: {
  model: string | null;
  traits: Traits;
  onTraits(traits: Traits): void;
  /** Open from elsewhere too: the composer's `/effort`. */
  open?: boolean;
  onOpenChange?(open: boolean): void;
}) {
  const models = useQuery(modelsQuery);
  const caps = capabilitiesOf(models.data?.data, model);
  const [own, setOwn] = useState(false);
  const open = openProp ?? own;
  const setOpen = onOpenChange ?? setOwn;
  const shown = hasTraits(caps);
  const bars = useSettings((s) => s.effortDisplay) === "bars";
  useEffect(() => {
    if (!shown) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.repeat || !matches("composer.traits", e)) return;
      if (e.target instanceof Element && e.target.closest("[data-terminal-id], [data-command-palette]")) return;
      e.preventDefault();
      setOpen(!open);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [shown, open, setOpen]);
  if (!caps || !shown) return null;
  const label = traitsLabel(caps, traits);
  const effort = shownEffort(caps, traits.effort);
  const glyph = bars && !caps.thinking_toggle && !traits.fast ? effortGlyph(caps.efforts, effort) : null;
  return (
    <Menu open={open} onOpenChange={setOpen}>
      <Tooltip>
        <TooltipTrigger
          render={
            <MenuTrigger
              render={
                <button
                  type="button"
                  aria-label={label}
                  className="flex h-11 max-w-48 min-w-11 shrink-0 items-center md:h-7 md:min-w-0 md:shrink gap-1.5 rounded-(--control-radius) px-2 text-sm whitespace-nowrap text-muted-foreground hover:bg-accent hover:text-foreground data-popup-open:bg-accent data-popup-open:text-foreground"
                />
              }
            />
          }
        >
          <BrainIcon className="size-3.5 shrink-0" />
          {glyph ? <EffortGlyph {...glyph} /> : <span className="min-w-0 truncate">{label}</span>}
          <ChevronDownIcon className="size-3 shrink-0 opacity-70" />
        </TooltipTrigger>
        <TooltipPopup side="top">
          {label} ({TRAITS_SHORTCUT}{caps.efforts.length > 1 ? `; ${EFFORT_STEP_SHORTCUTS} step the effort` : ""})
        </TooltipPopup>
      </Tooltip>
      <MenuPopup side="top" align="start">
        {caps.efforts.length > 1 && (
          <MenuGroup>
            <MenuGroupLabel>{caps.thinking_toggle ? "Thinking" : "Effort"}</MenuGroupLabel>
            <MenuRadioGroup
              value={caps.thinking_toggle ? (effort === "off" ? "off" : "on") : (effort ?? "")}
              onValueChange={(v) => {
                const next = caps.thinking_toggle ? (v === "off" ? "off" : THINKING_ON) : (v as Effort);
                onTraits({ ...traits, effort: next });
              }}
            >
              {caps.thinking_toggle
                ? (["on", "off"] as const).map((v) => (
                    <MenuRadioItem key={v} value={v} hideIndicator closeOnClick>
                      {v === "on" ? "On" : "Off"}
                    </MenuRadioItem>
                  ))
                : caps.efforts.map((e) => (
                    <MenuRadioItem key={e} value={e} hideIndicator closeOnClick>
                      <span className="flex min-w-0 items-center gap-1.5">
                        {EFFORT_LABELS[e]}
                        {e === caps.default_effort && (
                          <Badge variant="outline" size="sm">
                            Default
                          </Badge>
                        )}
                      </span>
                    </MenuRadioItem>
                  ))}
            </MenuRadioGroup>
          </MenuGroup>
        )}
        {caps.fast && (
          <>
            {caps.efforts.length > 1 && <MenuSeparator />}
            <MenuGroup>
              <MenuGroupLabel>Fast mode</MenuGroupLabel>
              <MenuRadioGroup value={traits.fast ? "on" : "off"} onValueChange={(v) => onTraits({ ...traits, fast: v === "on" })}>
                {(["on", "off"] as const).map((v) => (
                  <MenuRadioItem key={v} value={v} hideIndicator closeOnClick>
                    {v === "on" ? "On" : "Off"}
                  </MenuRadioItem>
                ))}
              </MenuRadioGroup>
            </MenuGroup>
          </>
        )}
      </MenuPopup>
    </Menu>
  );
}
