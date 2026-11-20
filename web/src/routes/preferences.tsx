// Settings pages kept in this browser, after T3 Code's (MIT; see
// THIRD_PARTY_NOTICES.md): AppearanceSettingsPanel, TypographySettings,
// NotificationSettings, its defaults for new threads, KeybindingsSettings,
// its Diff rows and AboutSettingsPanel.
import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { ChevronDownIcon, EllipsisIcon, MonitorIcon, MoonIcon, SearchIcon, SunIcon, TriangleAlertIcon, Undo2Icon } from "lucide-react";
import { type KeyboardEvent, type ReactNode, useState } from "react";
import { versionQuery } from "@/api/queries";
import { ACCESS_MODES, type Access } from "@/components/chat/access-picker";
import { ModelPicker } from "@/components/chat/model-picker";
import { BoardNoticeSettings } from "@/components/board-notice-settings";
import { PhoneNotifications } from "@/components/phone-notifications";
import { Choice } from "@/components/page";
import { SettingsRow, SettingsSection } from "@/components/settings-layout";
import { ThreadDetailsItemsMenuItems } from "@/components/thread-details";
import { Button } from "@/components/ui/button";
import { Dialog, DialogHeader, DialogPanel, DialogPopup, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "@/components/ui/menu";
import { Switch } from "@/components/ui/switch";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { Tooltip, TooltipPopup, TooltipTrigger } from "@/components/ui/tooltip";
import { showCopiedNotice } from "@/components/ui/toast";
import { DEFAULT_CODE_FONT_STACK, DEFAULT_SANS_FONT_STACK } from "@/lib/appearance";
import { desktop as inDesktop } from "@/lib/desktop";
import {
  type Command,
  COMMANDS,
  commandLabel,
  conflicts,
  defaultKeys,
  formatShortcut,
  type KeybindingGroup,
  shortcutOf,
  useKeybindings,
} from "@/lib/keybindings";
import {
  type AppearanceMode,
  DEFAULT_SETTINGS,
  detailsVisibility,
  MAX_CONTRAST,
  MIN_CONTRAST,
  type NotificationMode,
  type Settings,
  THREAD_DETAILS_ITEMS,
  updateSettings,
  useSettings,
} from "@/lib/settings";
import { useUi } from "@/lib/store";
import { SettingsPage } from "./settings";

/** T3 Code's SettingResetButton: shown beside a row's title once it differs from the default. */
function ResetButton({ label, onClick }: { label: string; onClick(): void }) {
  return (
    <Tooltip>
      <TooltipTrigger
        render={
          <Button
            size="icon-micro"
            variant="ghost-muted"
            aria-label={`Reset ${label} to default`}
            onClick={(e) => {
              e.stopPropagation();
              onClick();
            }}
          />
        }
      >
        <Undo2Icon className="size-3" />
      </TooltipTrigger>
      <TooltipPopup>Reset to default</TooltipPopup>
    </Tooltip>
  );
}

/** A row's title with its reset button, while the setting differs from its default. */
function Titled<K extends keyof Settings>({ title, keys }: { title: string; keys: K[] }) {
  const changed = useSettings((s) => keys.some((k) => s[k] !== DEFAULT_SETTINGS[k]));
  return (
    <>
      {title}
      {changed && <ResetButton label={title.toLowerCase()} onClick={() => updateSettings(Object.fromEntries(keys.map((k) => [k, DEFAULT_SETTINGS[k]])))} />}
    </>
  );
}

const MODES: { value: AppearanceMode; label: string; icon: ReactNode }[] = [
  { value: "system", label: "System", icon: <MonitorIcon className="size-3.5" /> },
  { value: "light", label: "Light", icon: <SunIcon className="size-3.5" /> },
  { value: "dark", label: "Dark", icon: <MoonIcon className="size-3.5" /> },
];

/** One font family field, its default shown as its placeholder (T3 Code's FontFamilySettingsRow). */
function FontRow({ id, title, description, setting, placeholder }: { id: string; title: string; description: string; setting: "fontSans" | "fontPrompt" | "fontCode" | "fontTerminal"; placeholder: string }) {
  const value = useSettings((s) => s[setting]);
  const [typed, setTyped] = useState<string | null>(null);
  const commit = () => {
    if (typed !== null) updateSettings({ [setting]: typed.trim() });
    setTyped(null);
  };
  return (
    <SettingsRow
      id={id}
      title={<Titled title={title} keys={[setting]} />}
      description={description}
      control={
        <Input
          aria-label={title}
          className="w-full sm:w-64"
          size="sm"
          placeholder={placeholder}
          value={typed ?? value}
          onChange={(e) => setTyped(e.target.value)}
          onBlur={commit}
          onKeyDown={(e) => e.key === "Enter" && commit()}
          style={value ? { fontFamily: `${value}, ${setting === "fontSans" || setting === "fontPrompt" ? DEFAULT_SANS_FONT_STACK : DEFAULT_CODE_FONT_STACK}` } : undefined}
        />
      }
    />
  );
}

const firstFamily = (stack: string) => stack.split(",")[0].replaceAll('"', "").trim();

/** Settings → Appearance: light, dark or the system's, the contrast, what the composer and thread details show, and the fonts. */
export function AppearanceSettings() {
  const s = useSettings();
  const shown = THREAD_DETAILS_ITEMS.filter((i) => detailsVisibility(s.threadDetailsItems)[i.id]).length;
  const ratio = (s.contrast - MIN_CONTRAST) / (MAX_CONTRAST - MIN_CONTRAST);
  return (
    <SettingsPage title="Appearance">
      <SettingsSection title="Theme">
        <SettingsRow
          id="theme"
          title={<Titled title="Color scheme" keys={["appearance"]} />}
          description="Light, dark, or follow your system's setting."
          control={
            <ToggleGroup
              aria-label="Color scheme"
              variant="segmented"
              value={[s.appearance]}
              onValueChange={(v) => {
                const next = v[0];
                if (next === "system" || next === "light" || next === "dark") updateSettings({ appearance: next });
              }}
            >
              {MODES.map((m) => (
                <ToggleGroupItem key={m.value} value={m.value} aria-label={m.label} className="gap-1.5 px-2.5">
                  {m.icon}
                  {m.label}
                </ToggleGroupItem>
              ))}
            </ToggleGroup>
          }
        />
      </SettingsSection>
      <SettingsSection title="Interface">
        <SettingsRow
          id="contrast"
          title={<Titled title="Contrast" keys={["contrast"]} />}
          description="Adjust the contrast of colors and borders across the interface."
          control={
            <div className="flex w-full items-center gap-3 sm:w-52">
              <output className="min-w-12 rounded-md bg-muted px-2 py-1 text-center font-mono text-xs font-medium tabular-nums text-foreground" htmlFor="appearance-contrast">
                {s.contrast}%
              </output>
              <input
                id="appearance-contrast"
                aria-label="Contrast"
                type="range"
                min={MIN_CONTRAST}
                max={MAX_CONTRAST}
                step={5}
                value={s.contrast}
                className="min-w-0 max-md:min-h-11 flex-1 accent-primary"
                style={{ "--settings-slider-progress": `${ratio * 100}%` } as React.CSSProperties}
                onChange={(e) => {
                  const contrast = Number(e.currentTarget.value);
                  if (Number.isInteger(contrast) && contrast >= MIN_CONTRAST && contrast <= MAX_CONTRAST) updateSettings({ contrast });
                }}
              />
            </div>
          }
        />
        <SettingsRow
          id="thread-details-items"
          title={<Titled title="Thread details" keys={["threadDetailsItems"]} />}
          description="Choose what the thread details card shows. You can also right-click the card."
          control={
            <Menu>
              <MenuTrigger
                render={<Button variant="outline" size="sm" className="w-full justify-between sm:w-40" aria-label={`Thread details: ${shown} of ${THREAD_DETAILS_ITEMS.length} on`} />}
              >
                {shown} of {THREAD_DETAILS_ITEMS.length} on
                <ChevronDownIcon aria-hidden />
              </MenuTrigger>
              <MenuPopup align="end">
                <ThreadDetailsItemsMenuItems />
              </MenuPopup>
            </Menu>
          }
        />
        <SettingsRow
          id="effort-display"
          title={<Titled title="Effort display" keys={["effortDisplay"]} />}
          description="Show reasoning effort in the composer as its name, such as High, or as bars."
          control={
            <Choice
              label="Effort display"
              className="w-full sm:w-40"
              value={s.effortDisplay}
              options={[
                ["label", "Word (default)"],
                ["bars", "Bars"],
              ]}
              onChange={(effortDisplay) => updateSettings({ effortDisplay })}
            />
          }
        />
      </SettingsSection>
      <SettingsSection title="Typography">
        <FontRow id="interface-font" title="Interface font" setting="fontSans" description="Everything outside code blocks and the terminal." placeholder={firstFamily(DEFAULT_SANS_FONT_STACK)} />
        <FontRow id="prompt-font" title="Prompt font" setting="fontPrompt" description="Only the box you write prompts in. Mono works well here." placeholder={s.fontSans || "Interface font"} />
        <FontRow id="code-font" title="Code font" setting="fontCode" description="Code blocks, diffs, and file previews." placeholder={firstFamily(DEFAULT_CODE_FONT_STACK)} />
        <FontRow id="terminal-font" title="Terminal font" setting="fontTerminal" description="Terminals; new ones pick up a change." placeholder={s.fontCode || "Code font"} />
      </SettingsSection>
    </SettingsPage>
  );
}

const NOTIFICATION_MODES: [NotificationMode, string][] = [
  ["off", "Off"],
  ["notifications", "Notifications only"],
  ["sound", "Sound only"],
  ["notifications-and-sound", "Notifications with sound"],
];

/** Settings → Notifications (T3 Code's NotificationSettings): when a thread finishes, fails, or needs input or approval. */
export function NotificationSettings() {
  const legacy = useUi((s) => s.notifications);
  const chosen = useSettings((s) => s.notificationMode);
  const mode = chosen === "off" && legacy ? "notifications" : chosen;
  const toasts = useSettings((s) => s.inAppNotifications);
  const badge = useSettings((s) => s.titleBadge);
  const [message, setMessage] = useState<string | null>(null);
  const choose = async (next: NotificationMode) => {
    setMessage(null);
    if ((next === "notifications" || next === "notifications-and-sound") && !inDesktop) {
      if (typeof Notification === "undefined") {
        setMessage("Notifications need a supported browser over HTTPS. Sound only is still available.");
        return;
      }
      const permission = Notification.permission === "granted" ? "granted" : await Notification.requestPermission().catch(() => "denied" as const);
      if (permission !== "granted") {
        setMessage("Allow notifications in your browser's site settings, then choose this option again. Sound only is still available.");
        return;
      }
    }
    useUi.getState().setNotifications(false);
    updateSettings({ notificationMode: next });
  };
  return (
    <SettingsPage title="Notifications">
      <SettingsSection title="Threads">
        <SettingsRow
          id="thread-notifications"
          title="Thread notifications"
          description={message ?? `Alerts when a thread finishes, fails, or needs input or approval while ${inDesktop ? "Anastro" : "this tab"} is in the background.`}
          control={<Choice label="Thread notifications" className="w-full sm:w-56" value={mode} options={NOTIFICATION_MODES} onChange={(v) => void choose(v)} />}
        />
        <SettingsRow
          id="in-app-notifications"
          title="In-app notifications"
          description="A toast in the app for the same, while you're looking at it too."
          control={<Switch aria-label="In-app notifications" checked={toasts} onCheckedChange={(on) => updateSettings({ inAppNotifications: !!on })} />}
        />
        <SettingsRow
          id="title-badge"
          title={inDesktop ? "Badge" : "Tab title badge"}
          description={
            inDesktop
              ? "Count the threads waiting for your approval or answer on Anastro's icon and in the menu bar."
              : "Count the threads waiting for your approval or answer in the tab's title."
          }
          control={<Switch aria-label={inDesktop ? "Badge" : "Tab title badge"} checked={badge} onCheckedChange={(on) => updateSettings({ titleBadge: !!on })} />}
        />
      </SettingsSection>
      <BoardNoticeSettings />
      <PhoneNotifications />
    </SettingsPage>
  );
}

/** Settings → Defaults: what a new thread starts with until you pick otherwise (T3 Code's defaults for new threads). */
export function DefaultsSettings() {
  const model = useSettings((s) => s.defaultModel);
  const access = useSettings((s) => s.defaultAccess);
  return (
    <SettingsPage title="Defaults">
      <SettingsSection title="New threads">
        <SettingsRow
          id="default-model"
          title={<Titled title="Default model" keys={["defaultModel"]} />}
          description={model ? "New threads start on this model." : "New threads start on the org's default account's model."}
          control={<ModelPicker model={model} onModel={(defaultModel) => updateSettings({ defaultModel })} />}
        />
        <SettingsRow
          id="default-access"
          title={<Titled title="Default access mode" keys={["defaultAccess"]} />}
          description="Whether a new thread asks before commands and machine changes."
          control={
            <Choice
              label="Default access mode"
              className="w-full sm:w-48"
              value={access ?? "server"}
              options={[
                ["server", "Cluster default"],
                ...(Object.entries(ACCESS_MODES) as [Access, (typeof ACCESS_MODES)[Access]][]).map(([v, m]) => [v, m.label] as const),
              ]}
              onChange={(v) => updateSettings({ defaultAccess: v === "server" ? null : (v as Access) })}
            />
          }
        />
      </SettingsSection>
    </SettingsPage>
  );
}

/** Settings → Diff: how the Diff panel opens and what it leaves out. */
export function DiffSettings() {
  const prefs = useUi((s) => s.diffPrefs);
  const hide = useSettings((s) => s.hideTestFiles);
  const proactive = useSettings((s) => s.proactiveDiff);
  return (
    <SettingsPage title="Diff">
      <SettingsSection title="Diff panel">
        <SettingsRow
          id="diff-layout"
          title="Default diff layout"
          description="Show changes stacked, one side over the other, or split side by side."
          control={
            <Choice
              label="Default diff layout"
              value={prefs.layout}
              options={[
                ["stacked", "Stacked"],
                ["split", "Split"],
              ]}
              onChange={(layout) => useUi.getState().setDiffPrefs({ layout })}
            />
          }
        />
        <SettingsRow
          id="diff-whitespace"
          title="Hide whitespace changes"
          description="Lines that differ only in whitespace compare equal."
          control={<Switch aria-label="Hide whitespace changes" checked={!!prefs.ignoreWhitespace} onCheckedChange={(on) => useUi.getState().setDiffPrefs({ ignoreWhitespace: !!on })} />}
        />
        <SettingsRow
          id="hide-test-files"
          title="Hide test files"
          description="Leave tests, fixtures and snapshots out of the diff. The Diff panel's flask button does the same."
          control={<Switch aria-label="Hide test files" checked={hide} onCheckedChange={(on) => updateSettings({ hideTestFiles: !!on })} />}
        />
        <SettingsRow
          id="proactive-diff"
          title="Open the diff when a turn changes files"
          description="When a run ends with changes, show them in the right panel, unless you've picked something there since it started."
          control={<Switch aria-label="Open the diff when a turn changes files" checked={proactive} onCheckedChange={(on) => updateSettings({ proactiveDiff: !!on })} />}
        />
      </SettingsSection>
    </SettingsPage>
  );
}

/** A shortcut as keycaps (T3 Code's KeybindingPill). */
function Pill({ value }: { value: string }) {
  return <kbd className="inline-flex h-6 min-w-6 items-center justify-center rounded-md border border-border/70 bg-muted/40 px-1.5 font-mono text-xs text-foreground">{formatShortcut(value)}</kbd>;
}

/** One command: its keys, a click to record new ones, conflicts flagged (T3 Code's KeybindingSettingsRow). */
function KeybindingRow({ command, label }: { command: Command; label: string }) {
  const custom = useKeybindings((s) => s.custom[command]);
  const keys = custom ?? defaultKeys(command);
  const [recording, setRecording] = useState(false);
  const [draft, setDraft] = useState<string | null>(null);
  const clashing = [...new Set((draft ? [draft] : keys).flatMap((k) => conflicts(command, k)))];
  const capture = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === "Tab") return;
    e.preventDefault();
    e.stopPropagation();
    if (e.key === "Escape") {
      setDraft(null);
      setRecording(false);
      e.currentTarget.blur();
      return;
    }
    if (e.key === "Enter" && draft) {
      useKeybindings.getState().set(command, [draft]);
      setDraft(null);
      setRecording(false);
      e.currentTarget.blur();
      return;
    }
    if ((e.key === "Backspace" || e.key === "Delete") && !e.metaKey && !e.ctrlKey && !e.altKey && !e.shiftKey) {
      setDraft(null);
      return;
    }
    const s = shortcutOf(e.nativeEvent);
    if (s) setDraft(s);
  };
  return (
    <SettingsRow
      className="group/row rounded-none"
      title={label}
      description={custom ? "Custom" : undefined}
      control={
        <div className="flex flex-wrap items-center justify-end gap-1.5">
          {clashing.length > 0 && (
            <Tooltip>
              <TooltipTrigger render={<span tabIndex={0} aria-label={`Conflicts with ${clashing.map(commandLabel).join(", ")}`} className="flex text-warning-foreground" />}>
                <TriangleAlertIcon className="size-4" />
              </TooltipTrigger>
              <TooltipPopup side="top" className="max-w-72">
                Also bound to {clashing.map(commandLabel).join(", ")}
              </TooltipPopup>
            </Tooltip>
          )}
          <span className="flex items-center opacity-0 transition-opacity group-focus-within/row:opacity-100 group-hover/row:opacity-100 has-data-popup-open:opacity-100 pointer-coarse:opacity-100">
            <Menu>
              <MenuTrigger render={<Button size="icon-xs" variant="ghost-muted" aria-label={`More actions for ${label}`} />}>
                <EllipsisIcon className="size-3.5" />
              </MenuTrigger>
              <MenuPopup align="end">
                <MenuItem disabled={!custom} onClick={() => useKeybindings.getState().set(command, null)}>
                  Reset to default
                </MenuItem>
                <MenuItem disabled={keys.length === 0} onClick={() => useKeybindings.getState().set(command, [])}>
                  Remove keybinding
                </MenuItem>
              </MenuPopup>
            </Menu>
          </span>
          {draft && (
            <Button
              size="sm"
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => {
                useKeybindings.getState().set(command, [draft]);
                setDraft(null);
                setRecording(false);
              }}
            >
              Save
            </Button>
          )}
          {recording || draft ? (
            <Input
              data-keybinding-capture=""
              autoFocus
              aria-label={`Keybinding for ${label}`}
              readOnly
              value={draft ? formatShortcut(draft) : ""}
              placeholder="Press shortcut"
              size="sm"
              className="w-44 font-mono"
              onBlur={() => {
                setRecording(false);
                setDraft(null);
              }}
              onKeyDown={capture}
            />
          ) : (
            <button
              type="button"
              onClick={() => setRecording(true)}
              aria-label={`Edit shortcut for ${label}${keys[0] ? `: ${formatShortcut(keys[0])}` : ""}`}
              className="-mr-1.5 inline-flex h-8 cursor-pointer items-center gap-1 rounded-md border border-transparent px-1.5 outline-none transition-colors hover:border-border/70 hover:bg-accent focus-visible:border-ring focus-visible:ring-3 focus-visible:ring-inset focus-visible:ring-ring/24 sm:h-7"
            >
              {keys.length ? keys.map((k) => <Pill key={k} value={k} />) : <span className="text-xs text-muted-foreground">Unassigned</span>}
            </button>
          )}
        </div>
      }
    />
  );
}

const GROUPS: KeybindingGroup[] = ["Navigation", "Threads", "Composer", "Terminal", "Panel"];

/** Settings → Keybindings (T3 Code's KeybindingsSettings): every command, its keys, and yours in their place. */
export function KeybindingSettings() {
  const [query, setQuery] = useState("");
  const custom = useKeybindings((s) => s.custom);
  const q = query.trim().toLowerCase();
  const rows = COMMANDS.filter(
    (c) =>
      !q ||
      c.id.toLowerCase().includes(q) ||
      c.label.toLowerCase().includes(q) ||
      (custom[c.id] ?? c.keys).some((k) => k.includes(q) || formatShortcut(k).toLowerCase().includes(q)),
  );
  return (
    <SettingsPage title="Keybindings">
      <SettingsSection
        id="keybindings"
        title="Keybindings"
        description="Click a shortcut, press the keys you want, then Enter or Save. Kept in this browser."
        headerAction={
          <Button size="xs" variant="outline" disabled={Object.keys(custom).length === 0} onClick={() => useKeybindings.setState({ custom: {} })}>
            Reset all
          </Button>
        }
      >
        <div className="flex flex-wrap items-center gap-2 px-3 py-3 sm:px-4">
          <div className="relative min-w-0 flex-1">
            <SearchIcon aria-hidden className="pointer-events-none absolute start-2.5 top-1/2 size-3.5 -translate-y-1/2 text-muted-foreground" />
            <Input aria-label="Search keybindings" placeholder="Search keybindings" size="sm" className="ps-8" value={query} onChange={(e) => setQuery(e.target.value)} />
          </div>
        </div>
      </SettingsSection>
      {rows.length === 0 ? (
        <p className="px-4 py-12 text-center text-sm text-muted-foreground">No keybindings match your search.</p>
      ) : (
        GROUPS.map((g) => {
          const inGroup = rows.filter((c) => c.group === g);
          return inGroup.length ? (
            <SettingsSection key={g} title={g}>
              {inGroup.map((c) => (
                <KeybindingRow key={c.id} command={c.id} label={c.label} />
              ))}
            </SettingsSection>
          ) : null;
        })
      )}
    </SettingsPage>
  );
}

/** The third-party notices shipped with the UI, loaded when asked for. */
function Licenses({ open, onOpenChange }: { open: boolean; onOpenChange(open: boolean): void }) {
  const notices = useQuery({
    queryKey: ["third-party-notices"],
    queryFn: () => import("../../THIRD_PARTY_NOTICES.md?raw").then((m) => m.default as string),
    enabled: open,
    staleTime: Infinity,
  });
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogPopup className="max-w-3xl">
        <DialogHeader>
          <DialogTitle>Open-source licenses</DialogTitle>
        </DialogHeader>
        <DialogPanel>
          <pre className="max-h-[60vh] overflow-auto text-xs whitespace-pre-wrap text-muted-foreground">{notices.data ?? "Loading…"}</pre>
        </DialogPanel>
      </DialogPopup>
    </Dialog>
  );
}

/** A value with a button that copies it, as Settings → About shows versions. */
function CopyValue({ label, value }: { label: string; value: string }) {
  return (
    <Tooltip>
      <TooltipTrigger
        render={
          <button
            type="button"
            aria-label={`Copy ${label} ${value}`}
            className="cursor-pointer font-mono text-2xs font-medium text-muted-foreground hover:text-foreground"
            onClick={() => void navigator.clipboard?.writeText(value).then(() => showCopiedNotice(`${label[0]!.toUpperCase()}${label.slice(1)} copied`, value))}
          />
        }
      >
        {value}
      </TooltipTrigger>
      <TooltipPopup>Copy {label}</TooltipPopup>
    </Tooltip>
  );
}

/** Settings → About (T3 Code's AboutSettingsPanel): the version, the welcome page and the licenses. */
export function AboutSettings() {
  const version = useQuery(versionQuery).data;
  const [licenses, setLicenses] = useState(false);
  const full = version
    ? [version.version, version.image_version && `release ${version.image_version}`, version.git_sha?.slice(0, 12)].filter(Boolean).join(" · ")
    : "";
  const ui = __ANASTRO_UI_SHA__;
  const same = !ui || !version?.git_sha || ui.startsWith(version.git_sha) || version.git_sha.startsWith(ui);
  return (
    <SettingsPage title="About">
      <SettingsSection title="App">
        <SettingsRow
          id="app-version"
          title={
            <span className="inline-flex items-baseline gap-2">
              <span>Version</span>
              {version && <CopyValue label="version" value={full} />}
            </span>
          }
          description="The version of Anastro the node serving this page runs. Fleet shows every node's."
        />
        <SettingsRow
          id="app-build"
          title={
            <span className="inline-flex items-baseline gap-2">
              <span>Build</span>
              <CopyValue label="build" value={ui ? ui.slice(0, 12) : "unknown"} />
            </span>
          }
          description={same ? "The commit this app's interface was built from." : "This app's interface was built from a different commit than the cluster runs."}
        />
        <SettingsRow
          id="welcome"
          title="Welcome"
          description="Link an inference account, create a project, and add connectors."
          control={
            <Button size="sm" variant="outline" render={<Link to="/welcome" />}>
              Open
            </Button>
          }
        />
      </SettingsSection>
      <SettingsSection title="Legal">
        <SettingsRow
          id="open-source-licenses"
          title="Open-source licenses"
          description="Notices for the open-source software the interface is built from and on."
          control={
            <Button size="sm" variant="outline" onClick={() => setLicenses(true)}>
              View licenses
            </Button>
          }
        />
      </SettingsSection>
      <Licenses open={licenses} onOpenChange={setLicenses} />
    </SettingsPage>
  );
}

