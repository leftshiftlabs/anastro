// T3 Code's model picker (MIT; see THIRD_PARTY_NOTICES.md): ProviderModelPicker,
// ModelPickerContent, ModelPickerSidebar and ModelListRow, with the org's
// linked accounts (§17) as its providers.
import { Toolbar } from "@base-ui/react/toolbar";
import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { ChevronDownIcon, SparklesIcon, StarIcon } from "lucide-react";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { api, ApiError, call } from "@/api/client";
import type { InferenceModel } from "@/api/types";
import { kindName } from "@/lib/inference";
import { useCompact } from "@/lib/compact";
import { matches } from "@/lib/keybindings";
import { mod, MOD, SHIFT } from "@/lib/shortcuts";
import { useUi } from "@/lib/store";
import { cn } from "@/lib/utils";
import { Badge } from "../ui/badge";
import { Button } from "../ui/button";
import { Combobox, ComboboxItem, ComboboxList, ComboboxSearchInput } from "../ui/combobox";
import { Dialog, DialogHeader, DialogPopup, DialogTitle, DialogTrigger } from "../ui/dialog";
import { Kbd } from "../ui/kbd";
import { Popover, PopoverPopup, PopoverTrigger } from "../ui/popover";
import { Tooltip, TooltipPopup, TooltipProvider, TooltipTrigger } from "../ui/tooltip";
import { ProviderIcon } from "./provider-icon";

export const modelsQuery = {
  queryKey: ["inference", "models"],
  queryFn: () => call(api.GET("/v1/inference/models")),
  retry: false,
  staleTime: 60_000,
};

export const MODEL_PICKER_SHORTCUT = `${MOD}${SHIFT}M`;

/** A model on an account, as the picker and its favorites name it. */
export const modelKey = (m: Pick<InferenceModel, "account" | "id">) => `${m.account}/${m.id}`;

type Account = { id: string; label: string; kind: string };

/** The linked accounts, in the order their models come. */
export function accountsOf(models: InferenceModel[]): Account[] {
  const seen = new Map<string, Account>();
  for (const m of models)
    if (!seen.has(m.account)) seen.set(m.account, { id: m.account, label: m.owned_by || kindName(m.account_kind), kind: m.account_kind });
  return [...seen.values()];
}

/**
 * What the picker lists: a search across every account; else the favorites,
 * in account order; else an account's models, its favorites first (T3 Code's
 * sortProviderModelItems).
 */
export function visibleModels(models: InferenceModel[], shown: string, query: string, favorites: ReadonlySet<string>): InferenceModel[] {
  const q = query.trim().toLowerCase();
  if (q) {
    const tokens = q.split(/\s+/);
    const label = (m: InferenceModel) => `${m.id} ${m.owned_by} ${kindName(m.account_kind)}`.toLowerCase();
    return models.filter((m) => tokens.every((t) => label(m).includes(t)));
  }
  if (shown === "favorites") return models.filter((m) => favorites.has(modelKey(m)));
  const of = models.filter((m) => m.account === shown);
  return [...of.filter((m) => favorites.has(modelKey(m))), ...of.filter((m) => !favorites.has(modelKey(m)))];
}

/**
 * The model the next message asks for, from the org's linked accounts (§17),
 * as T3 Code's provider picker: the accounts down the side under the
 * favorites, ⌘⇧M to open it, and ⌘1–9 to pick from what it lists.
 */
export function ModelPicker({
  model,
  onModel,
  open: shown,
  onOpenChange,
}: {
  model: string | null;
  onModel(model: string): void;
  /** Open from elsewhere too: the composer's `/model`. */
  open?: boolean;
  onOpenChange?(open: boolean): void;
}) {
  const [own, setOwn] = useState(false);
  const popup = useRef<HTMLDivElement>(null);
  const compact = useCompact();
  const open = shown ?? own;
  const badge = useQuery(modelsQuery).data?.data.find((m) => m.id === model)?.badge;
  const setOpen = onOpenChange ?? setOwn;
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.repeat || !matches("modelPicker.toggle", e)) return;
      if (e.target instanceof Element && e.target.closest("[data-terminal-id], [data-command-palette]")) return;
      e.preventDefault();
      setOpen(!open);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, setOpen]);
  const Trigger = compact ? DialogTrigger : PopoverTrigger;
  const trigger = (
    <Tooltip>
      <TooltipTrigger
        render={
          <Trigger
            render={
              <button
                type="button"
                aria-label="Model"
                className="flex h-11 min-w-0 max-w-56 flex-1 items-center md:h-7 md:flex-initial gap-1.5 rounded-(--control-radius) px-2 text-sm text-muted-foreground hover:bg-accent hover:text-foreground data-popup-open:bg-accent data-popup-open:text-foreground"
              />
            }
          />
        }
      >
        <SparklesIcon className="size-3.5 shrink-0" />
        <span className="truncate">{model ?? "Default model"}</span>
        {badge && (
          <Badge size="sm" variant="outline" title={badge.label}>
            {badge.short ?? badge.label}
          </Badge>
        )}
        <ChevronDownIcon className="size-3 shrink-0 opacity-70" />
      </TooltipTrigger>
      <TooltipPopup side="top">Model ({MODEL_PICKER_SHORTCUT})</TooltipPopup>
    </Tooltip>
  );
  const content = open && (
    <ModelPickerContent
      compact={compact}
      model={model}
      onModel={(m) => {
        onModel(m);
        setOpen(false);
      }}
      onClose={() => setOpen(false)}
    />
  );
  return compact ? (
    <Dialog open={open} onOpenChange={setOpen}>
      {trigger}
      <DialogPopup ref={popup} initialFocus={popup} className="overflow-hidden pb-[env(safe-area-inset-bottom)]">
        <DialogHeader className="shrink-0 py-4">
          <DialogTitle>Choose model</DialogTitle>
        </DialogHeader>
        {content}
      </DialogPopup>
    </Dialog>
  ) : (
    <Popover open={open} onOpenChange={setOpen}>
      {trigger}
      <PopoverPopup side="top" align="start" padding="none">
        {content}
      </PopoverPopup>
    </Popover>
  );
}

function ModelPickerContent({ model, onModel, onClose, compact }: { model: string | null; onModel(model: string): void; onClose(): void; compact: boolean }) {
  const models = useQuery(modelsQuery);
  const list = models.data?.data ?? [];
  const accounts = accountsOf(list);
  const favoriteKeys = useUi((s) => s.favoriteModels);
  const toggleFavorite = useUi((s) => s.toggleFavoriteModel);
  const favorites = new Set(favoriteKeys.filter((k) => list.some((m) => modelKey(m) === k)));
  const current = list.find((m) => m.id === model);
  const [picked, setPicked] = useState<string>();
  const [query, setQuery] = useState("");
  const search = useRef<HTMLInputElement>(null);
  const shown = picked ?? (favorites.size > 0 ? "favorites" : (current?.account ?? accounts[0]?.id ?? "favorites"));
  const searching = query.trim().length > 0;
  const visible = visibleModels(list, shown, query, favorites);
  const keys = visible.map(modelKey);
  const byKey = new Map(visible.map((m) => [modelKey(m), m]));
  const providers = ["favorites", ...accounts.map((a) => a.id)];

  // ⌘1–9 picks from the list; ⌘⇧↑ and ⌘⇧↓ step through the providers (T3 Code's modelPicker.jump and previous/nextProvider).
  const onKey = useRef<(e: KeyboardEvent) => void>(() => {});
  useLayoutEffect(() => {
    onKey.current = keyDown;
  });
  const keyDown = (e: KeyboardEvent) => {
    if (!mod(e) || e.altKey || e.defaultPrevented) return;
    const jump = /^Digit([1-9])$/.exec(e.code);
    if (jump && !e.shiftKey) {
      e.preventDefault();
      e.stopPropagation();
      const m = visible[Number(jump[1]) - 1];
      if (m) onModel(m.id);
      return;
    }
    if (e.shiftKey && (e.key === "ArrowUp" || e.key === "ArrowDown") && providers.length > 0) {
      e.preventDefault();
      e.stopPropagation();
      const i = providers.indexOf(shown);
      const step = e.key === "ArrowDown" ? 1 : -1;
      setQuery("");
      setPicked(providers[i < 0 ? 0 : (i + step + providers.length) % providers.length]);
    }
  };
  useEffect(() => {
    const listener = (e: KeyboardEvent) => onKey.current(e);
    window.addEventListener("keydown", listener, true);
    return () => window.removeEventListener("keydown", listener, true);
  }, []);

  const unavailable =
    models.error instanceof ApiError && models.error.status === 503
      ? models.error.message
      : models.isSuccess && list.length === 0
        ? "No model accounts are linked."
        : undefined;
  const showSidebar = !searching && accounts.length > 0;
  return (
    <TooltipProvider delay={0}>
      <div className={cn("relative flex min-h-0 max-h-86.5 w-screen max-w-90 flex-row overflow-hidden", compact && "h-[min(65dvh,30rem)] max-h-full w-full max-w-none flex-col")} data-model-picker-content>
        {showSidebar && (
          <ProviderSidebar
            compact={compact}
            accounts={accounts}
            shown={shown}
            onShow={(id) => {
              setPicked(id);
              if (!compact) search.current?.focus();
            }}
          />
        )}
        <Combobox<string>
          inline
          open
          items={keys}
          filter={null}
          autoHighlight
          value={current ? modelKey(current) : null}
          onValueChange={(key) => {
            const m = key ? byKey.get(key) : undefined;
            if (m) onModel(m.id);
          }}
        >
          <div className={cn("flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden bg-muted/40", showSidebar && (compact ? "border-t border-border/70" : "border-l border-border/70"))}>
            <ComboboxSearchInput
              ref={search}
              autoFocus={!compact}
              aria-label="Search models"
              placeholder="Search models..."
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Escape") {
                  e.preventDefault();
                  e.stopPropagation();
                  onClose();
                }
              }}
            />
            {models.isPending && <p className="px-3 py-3 text-sm text-muted-foreground">Loading models…</p>}
            {unavailable && (
              <div className="space-y-2 px-3 py-3 text-sm text-muted-foreground">
                <p>{unavailable}</p>
                <Link to="/settings" className="text-primary hover:underline">
                  Link an account in Settings → Inference
                </Link>
              </div>
            )}
            {models.isError && !unavailable && <p className="px-3 py-3 text-sm text-destructive-foreground">{models.error.message}</p>}
            {models.isSuccess && list.length > 0 && visible.length === 0 && (
              <p className="px-3 py-3 text-center text-sm text-muted-foreground">{searching ? "No matching models." : "No favorites yet."}</p>
            )}
            <ComboboxList>
              {visible.map((m, i) => {
                const key = modelKey(m);
                const favorite = favorites.has(key);
                const account = accounts.find((a) => a.id === m.account);
                return (
                  <ComboboxItem key={key} value={key} className="group relative w-full min-w-0! max-w-full cursor-pointer">
                    <div className="min-w-0 flex-1 text-left">
                      <div className="flex min-w-0 items-center gap-1.5">
                        <span className="min-w-0 truncate font-mono text-xs leading-snug font-medium">{m.id}</span>
                        {m.badge && (
                          <Badge size="sm" variant="outline">
                            {m.badge.label}
                          </Badge>
                        )}
                      </div>
                      <div className="mt-1 flex items-center gap-1.5">
                        <ProviderIcon kind={m.account_kind} label={account?.label ?? ""} className="size-3 text-[0.5rem]" />
                        <span className="truncate text-xs leading-snug font-normal text-muted-foreground/70">{account?.label}</span>
                      </div>
                    </div>
                    <div className="flex shrink-0 items-center gap-1.5">
                      {!compact && i < 9 && <Kbd>{`${MOD}${i + 1}`}</Kbd>}
                      <Tooltip>
                        <TooltipTrigger
                          render={
                            <Button
                              size="icon-xs"
                              variant="ghost-muted"
                              className="-mr-1 shrink-0"
                              onClick={(e) => {
                                e.stopPropagation();
                                toggleFavorite(key);
                              }}
                              onKeyDown={(e) => e.stopPropagation()}
                              aria-label={favorite ? "Remove from favorites" : "Add to favorites"}
                            >
                              <StarIcon className={cn("size-3.5 sm:size-3", favorite && "fill-current text-warning")} />
                            </Button>
                          }
                        />
                        <TooltipPopup side="top" align="center">
                          {favorite ? "Remove from favorites" : "Add to favorites"}
                        </TooltipPopup>
                      </Tooltip>
                    </div>
                  </ComboboxItem>
                );
              })}
            </ComboboxList>
          </div>
        </Combobox>
      </div>
    </TooltipProvider>
  );
}

const SIDE_BUTTON =
  "relative isolate flex aspect-square w-full cursor-pointer items-center justify-center rounded-md transition-colors hover:bg-foreground/10 focus-visible:bg-foreground/10 focus-visible:outline-none aria-pressed:bg-background";

/** Favorites, then an icon per account (T3 Code's ModelPickerSidebar). */
function ProviderSidebar({ accounts, shown, onShow, compact }: { accounts: Account[]; shown: string; onShow(id: string): void; compact: boolean }) {
  const item = (id: string, label: string, icon: React.ReactNode) => (
    <div key={id} className={compact ? "relative shrink-0" : "relative w-full"} data-model-picker-provider={id}>
      {!compact && shown === id && <div className="pointer-events-none absolute top-1/2 -right-1 z-10 h-5 w-0.75 -translate-y-1/2 rounded-l-full bg-primary" />}
      <Tooltip>
        <TooltipTrigger
          render={
            <Toolbar.Button className={compact ? "flex min-h-11 items-center gap-2 rounded-md px-3 text-sm whitespace-nowrap aria-pressed:bg-accent" : SIDE_BUTTON} type="button" aria-label={label} aria-pressed={shown === id} onClick={() => onShow(id)}>
              {icon}
              {compact && <span>{label}</span>}
            </Toolbar.Button>
          }
        />
        <TooltipPopup side="left" sideOffset={8} align="center">
          {label}
        </TooltipPopup>
      </Tooltip>
    </div>
  );
  return (
    <Toolbar.Root className={cn("shrink-0 overflow-hidden bg-muted/30", compact ? "w-full" : "w-11")} data-model-picker-sidebar aria-label="Providers" orientation={compact ? "horizontal" : "vertical"}>
      <div className={cn("overscroll-contain [scrollbar-width:none]", compact ? "overflow-x-auto" : "h-full overflow-y-auto")}>
        <div className={cn("relative flex gap-1 p-1", compact ? "w-max min-w-full" : "min-h-full flex-col")}>
          {item("favorites", "Favorites", <StarIcon className="size-5 shrink-0 fill-current" aria-hidden />)}
          {!compact && <div className="border-b border-border/70" aria-hidden="true" />}

          {accounts.map((a) => item(a.id, `${a.label} (${kindName(a.kind)})`, <ProviderIcon kind={a.kind} label={a.label} className="size-5" />))}
        </div>
      </div>
    </Toolbar.Root>
  );
}
