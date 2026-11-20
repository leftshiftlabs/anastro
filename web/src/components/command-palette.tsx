// T3 Code's command palette (MIT; see THIRD_PARTY_NOTICES.md): CommandPalette,
// CommandPaletteContent and CommandPaletteResults, on Base UI's autocomplete.
import { useQueries, useQuery } from "@tanstack/react-query";
import { useNavigate, useParams } from "@tanstack/react-router";
import {
  ArrowDownIcon,
  ArrowLeftIcon,
  ArrowUpIcon,
  Building2Icon,
  ChartColumnIcon,
  ChevronRightIcon,
  CopyIcon,
  FileIcon,
  FileSearchIcon,
  FolderIcon,
  FolderPlusIcon,
  MessageSquareIcon,
  MonitorIcon,
  MoonIcon,
  PanelRightIcon,
  SettingsIcon,
  SquareKanbanIcon,
  SquarePenIcon,
  SunIcon,
  TextSearchIcon,
} from "lucide-react";
import { type KeyboardEvent, useEffect, useState } from "react";
import { boardsQuery, threadsQuery } from "@/api/queries";
import type { Thread } from "@/api/types";
import { registerSensitiveStateCleanup } from "@/lib/account-generation";
import { filterGroups, type PaletteGroup, type PaletteItem, type PaletteSubmenu, RECENT_THREAD_LIMIT, rootGroups } from "@/lib/command-palette";
import { requestFind } from "@/lib/find";
import { ago } from "@/lib/format";
import { useCurrent } from "@/lib/org";
import { matches, shortcutLabel } from "@/lib/keybindings";
import { updateSettings, useSettings } from "@/lib/settings";
import { useUi } from "@/lib/store";
import { openAddProject } from "./add-project";
import { openNewBoard } from "./new-board";
import { openNewOrg } from "./new-org";
import { openFileSearch } from "./file-search";
import { copyThreadReference } from "./thread-menu";
import {
  Command,
  CommandCollection,
  CommandDialog,
  CommandDialogPopup,
  CommandFooter,
  CommandGroup,
  CommandGroupLabel,
  CommandInput,
  CommandItem,
  CommandList,
  CommandPanel,
  CommandShortcut,
} from "./ui/command";
import { Kbd, KbdGroup } from "./ui/kbd";

const ICON = "size-4 text-icon-muted";

// Opening the palette from elsewhere, maybe at a submenu, as T3 Code's commandPaletteBus.
const openers = new Set<(view?: string) => void>();
export const openCommandPalette = (view?: "action:new-thread-in") => openers.forEach((open) => open(view));

/** ⌘K: search threads across the org's projects, the projects, and actions (T3 Code's command palette). */
export function CommandPalette() {
  const [open, setOpen] = useState(false);
  const [view, setView] = useState<string>();
  useEffect(() => {
    const onKey = (e: globalThis.KeyboardEvent) => {
      if (!matches("commandPalette.toggle", e)) return;
      if (e.target instanceof Element && e.target.closest("[data-terminal-id]")) return;
      e.preventDefault();
      e.stopPropagation();
      setView(undefined);
      setOpen((o) => !o);
    };
    const show = (at?: string) => {
      setView(at);
      setOpen(true);
    };
    openers.add(show);
    const stopAccountCleanup = registerSensitiveStateCleanup(() => {
      setView(undefined);
      setOpen(false);
    });
    window.addEventListener("keydown", onKey, true);
    return () => {
      stopAccountCleanup();
      openers.delete(show);
      window.removeEventListener("keydown", onKey, true);
    };
  }, []);
  return (
    <CommandDialog open={open} onOpenChange={setOpen}>
      <CommandDialogPopup
        aria-label="Command palette"
        className="overflow-hidden"
        data-command-palette
        // What a command focused (find's field) keeps the focus.
        finalFocus={() => {
          const at = document.activeElement;
          return !at || at === document.body || !!at.closest("[data-command-palette]");
        }}
      >
        {open && <Palette key={view} initial={view} close={() => setOpen(false)} />}
      </CommandDialogPopup>
    </CommandDialog>
  );
}

function Palette({ initial, close }: { initial?: string; close(): void }) {
  const navigate = useNavigate();
  const { org, orgs, project, projects } = useCurrent();
  const setOrg = useUi((s) => s.setOrg);
  const { threadId } = useParams({ strict: false }) as { threadId?: string };
  const togglePanel = useUi((s) => s.togglePanel);
  const appearance = useSettings((s) => s.appearance);
  const [query, setQuery] = useState("");
  // The submenus open, by value, so they show what's current.
  const [views, setViews] = useState<string[]>(initial ? [initial] : []);

  const lists = useQueries({ queries: projects.map((p) => threadsQuery(p.id)) });
  const boards = useQuery({ ...boardsQuery(project?.id ?? ""), enabled: !!project && !project.one_off_for && !!project.boards });
  const projectName = new Map(projects.map((p) => [p.id, p.display_name]));
  const threads = lists
    .flatMap((l) => l.data ?? [])
    .filter((t) => t.status !== "archived")
    .sort((a, b) => Date.parse(b.created_at) - Date.parse(a.created_at));
  const threadItem = (t: Thread): PaletteItem => ({
    kind: "action",
    value: `thread:${t.id}`,
    title: t.title || "Untitled",
    searchTerms: [t.title, projectName.get(t.project) ?? "", t.id],
    description: [projectName.get(t.project), t.id === threadId ? "Current thread" : undefined].filter(Boolean).join(" · "),
    timestamp: ago(t.created_at),
    recency: Date.parse(t.created_at),
    icon: <MessageSquareIcon className={ICON} />,
    run: () => void navigate({ to: "/projects/$projectId/threads/$threadId", params: { projectId: t.project, threadId: t.id } }),
  });
  const newThreadIn = (projectId: string) => () => void navigate({ to: "/projects/$projectId", params: { projectId } });
  const projectItems: PaletteItem[] = projects.map((p) => ({
    kind: "action",
    value: `project:${p.id}`,
    title: p.display_name,
    searchTerms: [p.display_name],
    icon: <FolderIcon className={ICON} />,
    run: newThreadIn(p.id),
  }));

  const oneOff: PaletteItem = {
    kind: "action",
    value: "action:one-off-thread",
    title: "New one-off thread",
    searchTerms: ["new thread", "no project", "one-off", "chat"],
    icon: <SquarePenIcon className={ICON} />,
    run: () => void navigate({ to: "/one-off" }),
  };
  const actions: PaletteItem[] = [oneOff];
  if (project)
    actions.push({
      kind: "action",
      value: "action:new-thread",
      title: (
        <>
          New thread in <span className="font-semibold">{project.display_name}</span>
        </>
      ),
      searchTerms: ["new thread", "chat", "create", "draft"],
      icon: <SquarePenIcon className={ICON} />,
      ...(projects.length === 1 && { shortcut: shortcutLabel("chat.new") }),
      run: newThreadIn(project.id),
    });
  if (projects.length > 0)
    actions.push({
      kind: "submenu",
      value: "action:new-thread-in",
      title: "New thread in...",
      searchTerms: ["new thread", "project", "pick", "choose", "select"],
      icon: <SquarePenIcon className={ICON} />,
      ...(projects.length > 1 && { shortcut: shortcutLabel("chat.new") }),
      groups: [{ value: "projects", label: "Projects", items: [oneOff, ...projectItems] }],
    });
  if (orgs.length > 1)
    actions.push({
      kind: "submenu",
      value: "action:switch-org",
      title: "Switch org...",
      searchTerms: ["switch org", "organization", "change org", "team"],
      icon: <Building2Icon className={ICON} />,
      groups: [
        {
          value: "orgs",
          label: "Orgs",
          items: orgs.map((o) => ({
            kind: "action",
            value: `org:${o.id}`,
            title: o.name,
            searchTerms: [o.name],
            description: [o.personal ? "Personal" : undefined, o.id === org?.id ? "Current" : undefined].filter(Boolean).join(" · "),
            icon: <Building2Icon className={ICON} />,
            // Leave the old org's project first, or the URL would pick its org again.
            run: () => void navigate({ to: "/" }).then(() => setOrg(o.id)),
          })),
        },
      ],
    });
  if (threadId)
    actions.push({
      kind: "action",
      value: "action:find",
      title: "Find in current thread",
      searchTerms: ["find", "search", "messages"],
      icon: <TextSearchIcon className={ICON} />,
      shortcut: shortcutLabel("chat.find"),
      run: () => requestFind(),
    });
  const current = threadId ? threads.find((t) => t.id === threadId) : undefined;
  if (current)
    actions.push({
      kind: "action",
      value: "action:copy-thread-reference",
      title: "Copy thread reference",
      searchTerms: ["copy", "thread", "link", "reference", "mention"],
      icon: <CopyIcon className={ICON} />,
      shortcut: shortcutLabel("thread.copyReference"),
      run: () => copyThreadReference(current),
    });
  actions.push(
    {
      kind: "action",
      value: "action:go-to-file",
      title: "Go to file",
      searchTerms: ["file", "open", "quick open", "find file", "picker"],
      icon: <FileIcon className={ICON} />,
      shortcut: shortcutLabel("filePicker.open"),
      run: () => openFileSearch("files"),
    },
    {
      kind: "action",
      value: "action:search-contents",
      title: "Search project contents",
      searchTerms: ["search", "grep", "find in files", "contents", "text"],
      icon: <FileSearchIcon className={ICON} />,
      shortcut: shortcutLabel("projectSearch.open"),
      run: () => openFileSearch("contents"),
    },
    {
      kind: "action",
      value: "action:add-project",
      title: "Add project",
      searchTerms: ["add project", "new project", "create project"],
      icon: <FolderPlusIcon className={ICON} />,
      run: openAddProject,
    },
    ...(project && !project.one_off_for && project.boards
      ? [
          {
            kind: "action" as const,
            value: "action:new-board",
            title: "New board",
            description: project.display_name,
            searchTerms: ["new board", "create board", "kanban", "columns"],
            icon: <SquareKanbanIcon className={ICON} />,
            run: () => openNewBoard(project),
          },
          ...(boards.data ?? []).map((b) => ({
            kind: "action" as const,
            value: `board:${b.id}`,
            title: b.name,
            description: `Board in ${project.display_name}`,
            searchTerms: [b.name, `board ${b.name}`, "board", "kanban"],
            icon: <SquareKanbanIcon className={ICON} />,
            run: () => void navigate({ to: "/projects/$projectId/boards/$boardId", params: { projectId: project.id, boardId: b.id } }),
          })),
        ]
      : []),
    {
      kind: "action",
      value: "action:new-org",
      title: "New org",
      searchTerms: ["new org", "create org", "organization", "team"],
      icon: <Building2Icon className={ICON} />,
      run: openNewOrg,
    },
    {
      kind: "action",
      value: "action:usage",
      title: "Open usage",
      searchTerms: ["usage", "tokens", "cost", "spend", "requests"],
      icon: <ChartColumnIcon className={ICON} />,
      shortcut: shortcutLabel("usage.open"),
      run: () => void navigate({ to: "/settings/usage" }),
    },
    {
      kind: "action",
      value: "action:toggle-panel",
      title: "Toggle right panel",
      searchTerms: ["toggle right panel", "inspector", "diff", "files", "terminal", "machine"],
      icon: <PanelRightIcon className={ICON} />,
      shortcut: shortcutLabel("rightPanel.toggle"),
      run: togglePanel,
    },
    {
      kind: "submenu",
      value: "action:change-appearance",
      title: "Change appearance",
      searchTerms: ["change appearance", "theme", "light", "dark", "mode", "toggle"],
      icon: <MonitorIcon className={ICON} />,
      groups: [
        {
          value: "appearance",
          label: "Change appearance",
          items: (["system", "light", "dark"] as const).map((mode) => ({
            kind: "action" as const,
            value: `appearance:${mode}`,
            title: mode === "system" ? "System" : mode === "light" ? "Light" : "Dark",
            searchTerms: [mode, "appearance", "mode"],
            icon: mode === "system" ? <MonitorIcon className={ICON} /> : mode === "light" ? <SunIcon className={ICON} /> : <MoonIcon className={ICON} />,
            description: appearance === mode ? "Current" : undefined,
            run: () => updateSettings({ appearance: mode }),
          })),
        },
      ],
    },
    {
      kind: "action",
      value: "action:settings",
      title: "Open settings",
      searchTerms: ["settings", "preferences", "account", "members", "inference"],
      icon: <SettingsIcon className={ICON} />,
      run: () => void navigate({ to: "/settings" }),
    },
  );

  const view = actions.find((a): a is PaletteSubmenu => a.kind === "submenu" && a.value === views[views.length - 1]);
  const groups: PaletteGroup[] = view ? view.groups : rootGroups(actions, threads.slice(0, RECENT_THREAD_LIMIT).map(threadItem));
  const shown = filterGroups({ groups, query, inSubmenu: !!view, projects: projectItems, threads: threads.map(threadItem) });

  const run = (item: PaletteItem) => {
    if (item.kind === "submenu") {
      setViews((v) => [...v, item.value]);
      setQuery("");
      return;
    }
    close();
    item.run();
  };
  const back = () => {
    setViews((v) => v.slice(0, -1));
    setQuery("");
  };
  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === "Backspace" && query === "" && view) {
      e.preventDefault();
      back();
    }
  };

  return (
    <Command
      key={views.length}
      aria-label="Command palette"
      mode="none"
      items={shown}
      value={query}
      onValueChange={(v, details) => details.reason !== "item-press" && setQuery(v)}
    >
      <CommandInput
        placeholder={view ? "Search..." : "Search commands, projects, and threads..."}
        onKeyDown={onKeyDown}
        {...(view
          ? {
              startAddon: (
                <button type="button" className="flex cursor-pointer items-center" aria-label="Back" onClick={back}>
                  <ArrowLeftIcon />
                </button>
              ),
            }
          : {})}
      />
      <CommandPanel className="max-h-[min(28rem,70vh)]">
        {shown.length === 0 ? (
          <div className="py-10 text-center text-sm text-muted-foreground">
            {query.startsWith(">") ? "No matching actions." : "No matching commands, projects, or threads."}
          </div>
        ) : (
          <CommandList>
            {(group: PaletteGroup) => (
              <CommandGroup items={group.items} key={group.value}>
                <CommandGroupLabel>{group.label}</CommandGroupLabel>
                <CommandCollection>
                  {(item: PaletteItem) => (
                    <CommandItem key={item.value} value={item} onMouseDown={(e) => e.preventDefault()} onClick={() => run(item)}>
                      {item.icon}
                      {item.description ? (
                        <span className="flex min-w-0 flex-1 flex-col">
                          <span className="truncate text-sm text-foreground">{item.title}</span>
                          <span className="min-w-0 truncate text-xs text-muted-foreground/70">{item.description}</span>
                        </span>
                      ) : (
                        <span className="min-w-0 flex-1 truncate text-sm text-foreground">{item.title}</span>
                      )}
                      {item.timestamp && <span className="min-w-12 shrink-0 text-right text-xs text-muted-foreground/70 tabular-nums">{item.timestamp}</span>}
                      {item.shortcut && <CommandShortcut>{item.shortcut}</CommandShortcut>}
                      {item.kind === "submenu" && <ChevronRightIcon className="ms-auto -me-0.5 size-4 shrink-0 text-muted-foreground/70" />}
                    </CommandItem>
                  )}
                </CommandCollection>
              </CommandGroup>
            )}
          </CommandList>
        )}
      </CommandPanel>
      <CommandFooter className="max-sm:flex-col max-sm:items-start">
        <div className="flex items-center gap-3">
          <KbdGroup>
            <Kbd>
              <ArrowUpIcon />
            </Kbd>
            <Kbd>
              <ArrowDownIcon />
            </Kbd>
            <span>Navigate</span>
          </KbdGroup>
          <KbdGroup>
            <Kbd>Enter</Kbd>
            <span>Select</span>
          </KbdGroup>
          {view && (
            <KbdGroup>
              <Kbd>Backspace</Kbd>
              <span>Back</span>
            </KbdGroup>
          )}
          <KbdGroup>
            <Kbd>Esc</Kbd>
            <span>Close</span>
          </KbdGroup>
        </div>
      </CommandFooter>
    </Command>
  );
}
