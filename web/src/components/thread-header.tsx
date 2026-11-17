// The thread's header breadcrumb, as T3 Code's ChatHeader and
// WorkspaceBreadcrumb (MIT; see THIRD_PARTY_NOTICES.md): the project, the
// thread it was forked from (collapsing to "..." when there isn't room),
// and the title, which opens the thread's actions, as a right-click on the
// header does.
import { CardGate } from "./card-gate";
import { useQuery } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { BotIcon, ChevronDownIcon, FolderIcon } from "lucide-react";
import { type ComponentProps, type ReactNode, useEffect, useRef, useState } from "react";
import { projectsQuery, threadQuery } from "@/api/queries";
import type { ThreadDetail } from "@/api/types";
import { matches, shortcutLabel } from "@/lib/keybindings";
import { useUi } from "@/lib/store";
import { threadActionItems } from "@/lib/thread-actions";
import { cn } from "@/lib/utils";
import { NavToggle } from "./nav-toggle";
import { notify } from "./notices";
import { copyThreadReference, ThreadMenuItems, useThreadActions } from "./thread-menu";
import { Menu, MenuPopup } from "./ui/menu";
import { Tooltip, TooltipPopup, TooltipTrigger } from "./ui/tooltip";

/** What renaming to `title` does (T3 Code's resolveRenameCommit): blank is refused, unchanged is nothing. */
export function renameCommit(title: string, original: string): { action: "commit"; title: string } | { action: "reject-empty" } | { action: "noop" } {
  const trimmed = title.trim();
  if (trimmed.length === 0) return { action: "reject-empty" };
  if (trimmed === original) return { action: "noop" };
  return { action: "commit", title: trimmed };
}

function CrumbText({ className, ...props }: ComponentProps<"span">) {
  return (
    <span
      data-slot="workspace-breadcrumb-text"
      className={cn("block min-w-0 truncate [text-box:trim-both_cap_alphabetic] supports-[text-box:trim-both_cap_alphabetic]:py-1.5", className)}
      {...props}
    />
  );
}

function Crumb({ current, className, children }: { current?: boolean; className?: string; children: ReactNode }) {
  return (
    <li
      aria-current={current ? "page" : undefined}
      className={cn("flex min-w-0 items-center font-medium", current ? "text-foreground" : "shrink-0 text-muted-foreground", className)}
    >
      {children}
    </li>
  );
}

const Separator = ({ className }: { className?: string }) => (
  <li aria-hidden="true" className={cn("flex shrink-0 items-center text-icon-muted", className)}>
    <CrumbText>/</CrumbText>
  </li>
);

const crumbButton =
  "inline-flex min-w-0 max-w-full max-md:min-h-11 cursor-pointer items-center rounded-sm text-muted-foreground transition-colors hover:text-foreground focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring";

/** Whether the crumbs at their natural widths overflow the list (T3 Code's parent title collapse). */
function overflows(list: HTMLElement): boolean {
  const gap = Number.parseFloat(getComputedStyle(list).columnGap) || 0;
  const width = Array.from(list.children).reduce((total, item) => {
    const label = item.querySelector('[data-slot="workspace-breadcrumb-text"]');
    const ellipsis = item.querySelector("[data-parent-breadcrumb-ellipsis]");
    return (
      total +
      (item.firstElementChild?.getBoundingClientRect().width ?? 0) +
      (label && getComputedStyle(label).maxWidth === "none" ? label.scrollWidth - label.clientWidth : 0) -
      (ellipsis?.getBoundingClientRect().width ?? 0)
    );
  }, gap * (list.children.length - 1));
  return width > list.clientWidth;
}

/**
 * The thread's place and actions. `onFork` forks it from its latest entry;
 * `onRename`, when it may be renamed, saves a title.
 */
export function ThreadHeader({
  thread: t,
  onFork,
  onRename,
  children,
}: {
  thread: ThreadDetail["thread"];
  onFork?(): void;
  onRename?(title: string): void;
  children?: ReactNode;
}) {
  const navigate = useNavigate();
  const days = useUi((s) => s.autoSettleDays);
  const project = useQuery(projectsQuery).data?.find((p) => p.id === t.project);
  // A sub-agent's parent is the thread whose agent started it, a fork's the thread it was forked from.
  const parentId = t.spawned_by ?? t.forked_from;
  const parent = useQuery({ ...threadQuery(parentId ?? ""), enabled: !!parentId });
  const parentTitle = parent.data?.thread.title || "Parent thread";
  const [menu, setMenu] = useState<{ x: number; y: number } | null>(null);
  const [menuOpen, setMenuOpen] = useState(false);
  const [renaming, setRenaming] = useState<{ thread: string; title: string } | null>(null);
  const [collapse, setCollapse] = useState(false);
  const container = useRef<HTMLElement>(null);
  const committed = useRef(false);
  // Renaming from the menu waits for it to close, so the focus it gives back doesn't end the edit.
  const renameAfterMenu = useRef(false);
  const title = t.title || "Untitled";
  // The assistant's threads sit under it, not under the project that holds them.
  const assistantKind = t.kind === "assistant_home" || t.kind === "assistant_run";
  // Another thread, or one you may no longer rename, ends the edit.
  const editing = renaming?.thread === t.id && onRename ? renaming.title : null;

  const startRename = () => {
    if (!onRename) return;
    committed.current = false;
    setMenuOpen(false);
    setRenaming({ thread: t.id, title: t.title });
  };
  const commitRename = (value: string) => {
    setRenaming(null);
    const r = renameCommit(value, t.title);
    if (r.action === "reject-empty") notify("Thread title cannot be empty");
    else if (r.action === "commit") onRename?.(r.title);
  };
  const actions = useThreadActions({
    onRename: () => {
      renameAfterMenu.current = true;
    },
    onFork: onFork && (() => onFork()),
  });
  const openAt = (x: number, y: number) => {
    setMenu({ x, y });
    setMenuOpen(true);
  };

  // T3 Code's thread.copyReference: the thread on screen, as a link named for it.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.repeat || !matches("thread.copyReference", e)) return;
      if (e.target instanceof Element && e.target.closest("[data-terminal-id]")) return;
      // Copying a selection keeps the browser's ⌘C; this has Shift too, but a field's selection is still yours.
      e.preventDefault();
      copyThreadReference(t);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [t]);

  // The parent's title gives way to "..." when the crumbs don't fit, measured again as titles, fonts or the room change.
  const forked = !!parentId;
  useEffect(() => {
    const list = container.current?.querySelector("ol");
    if (!list || !forked) return;
    const measure = () => setCollapse(overflows(list));
    measure();
    const frame = requestAnimationFrame(measure);
    document.fonts?.addEventListener("loadingdone", measure);
    const observer = typeof ResizeObserver === "function" ? new ResizeObserver(measure) : undefined;
    observer?.observe(list);
    return () => {
      cancelAnimationFrame(frame);
      document.fonts?.removeEventListener("loadingdone", measure);
      observer?.disconnect();
    };
  }, [forked, project?.display_name, title, parentTitle, editing !== null]);

  const items = threadActionItems({
    thread: t,
    now: new Date(),
    days,
    canFind: true,
    boards: !!project?.boards,
    canFork: !!onFork,
    regenerating: actions.regenerating === t.id,
    shortcuts: {
      find: shortcutLabel("chat.find"),
      pin: shortcutLabel("thread.pin"),
      settle: shortcutLabel("thread.settle"),
      copyReference: shortcutLabel("thread.copyReference"),
    },
  });
  const anchor = menu && {
    getBoundingClientRect: () => ({ x: menu.x, y: menu.y, left: menu.x, top: menu.y, right: menu.x, bottom: menu.y, width: 0, height: 0, toJSON: () => ({}) }),
  };

  return (
    <header
      ref={container}
      className="@container/thread-header flex h-(--workspace-topbar-height) min-w-0 shrink-0 items-center gap-2 border-b px-4"
      onContextMenu={(e) => {
        if (editing !== null) return;
        e.preventDefault();
        openAt(e.clientX, e.clientY);
      }}
    >
      <NavToggle />
      <nav aria-label="Thread breadcrumb" className="min-w-0 flex-1 overflow-clip [overflow-clip-margin:2px]">
        <ol className="m-0 flex min-w-0 list-none items-center gap-2 p-0 text-sm sm:gap-3">
          {t.kind === "assistant_run" && (
            <>
              <Crumb className="shrink">
                <button type="button" onClick={() => void navigate({ to: "/assistant" })} className={cn(crumbButton, "gap-1.5")}>
                  <BotIcon className="size-3.5 shrink-0" />
                  <CrumbText>Assistant</CrumbText>
                </button>
              </Crumb>
              <Separator />
            </>
          )}
          {project && !assistantKind && (
            <>
              <Crumb className="shrink @max-[420px]/thread-header:hidden">
                <Tooltip>
                  <TooltipTrigger
                    render={
                      <button
                        type="button"
                        aria-label={`New thread in ${project.display_name}`}
                        onClick={() => void navigate({ to: "/projects/$projectId", params: { projectId: project.id } })}
                        className={cn(crumbButton, "gap-1.5")}
                      />
                    }
                  >
                    <FolderIcon className="size-3.5 shrink-0" />
                    <CrumbText className="max-w-40">{project.display_name}</CrumbText>
                  </TooltipTrigger>
                  <TooltipPopup side="top">New thread in {project.display_name}</TooltipPopup>
                </Tooltip>
              </Crumb>
              <Separator className="@max-[420px]/thread-header:hidden" />
            </>
          )}
          {parentId && !assistantKind && (
            <>
              <Crumb>
                <Tooltip>
                  <TooltipTrigger
                    render={
                      <button
                        type="button"
                        aria-label={`Open parent thread: ${parent.data?.thread.title ?? (t.spawned_by ? "the thread that started it" : "the thread it was forked from")}`}
                        onClick={() =>
                          void navigate({
                            to: "/projects/$projectId/threads/$threadId",
                            params: { projectId: parent.data?.thread.project ?? t.project, threadId: parentId },
                          })
                        }
                        className={crumbButton}
                      />
                    }
                  >
                    <CrumbText aria-hidden className={collapse ? "w-0" : undefined}>
                      {parentTitle}
                    </CrumbText>
                    {collapse && (
                      <span aria-hidden data-parent-breadcrumb-ellipsis>
                        ...
                      </span>
                    )}
                  </TooltipTrigger>
                  <TooltipPopup side="top">
                    {parent.data?.thread.title || (t.spawned_by ? "The thread that started this subagent" : "The thread this was forked from")}
                  </TooltipPopup>
                </Tooltip>
              </Crumb>
              <Separator />
            </>
          )}
          <Crumb current className="min-w-10 flex-1">
            {editing !== null ? (
              <input
                autoFocus
                dir="auto"
                aria-label="Thread title"
                className="min-w-0 flex-1 rounded-sm bg-transparent text-sm max-md:text-base font-medium text-foreground outline-none ring-1 ring-inset ring-ring/50 focus:ring-ring"
                defaultValue={editing}
                maxLength={200}
                onFocus={(e) => e.currentTarget.select()}
                onBlur={(e) => {
                  if (committed.current) return;
                  if (e.relatedTarget instanceof HTMLElement && e.relatedTarget.closest("button")) {
                    setRenaming(null);
                    return;
                  }
                  commitRename(e.currentTarget.value);
                }}
                onKeyDown={(e) => {
                  if (e.nativeEvent.isComposing || e.keyCode === 229) return;
                  if (e.key === "Enter") {
                    committed.current = true;
                    commitRename(e.currentTarget.value);
                  } else if (e.key === "Escape") {
                    committed.current = true;
                    setRenaming(null);
                  }
                }}
              />
            ) : (
              <Tooltip>
                <TooltipTrigger
                  render={
                    <button
                      type="button"
                      aria-label={`Thread actions for ${title}`}
                      aria-haspopup="menu"
                      onClick={(e) => {
                        // The second click of a double-click renames instead.
                        if (e.detail > 1) return;
                        const r = e.currentTarget.getBoundingClientRect();
                        openAt(r.left, r.bottom + 4);
                      }}
                      onDoubleClick={(e) => {
                        if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
                        startRename();
                      }}
                      className="group/thread-title inline-flex min-w-0 max-w-full max-md:min-h-11 cursor-pointer items-center gap-1 rounded-sm text-left focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
                    />
                  }
                >
                  <h1 className="min-w-0" dir="auto">
                    <CrumbText>{title}</CrumbText>
                  </h1>
                  <ChevronDownIcon
                    aria-hidden
                    className="size-3.5 shrink-0 text-muted-foreground opacity-0 transition-opacity group-hover/thread-title:opacity-100 group-focus-visible/thread-title:opacity-100 max-md:opacity-100 pointer-coarse:opacity-100"
                  />
                </TooltipTrigger>
                <TooltipPopup side="top">{title}</TooltipPopup>
              </Tooltip>
            )}
          </Crumb>
        </ol>
      </nav>
      <CardGate thread={t.id} project={project} />
      {children}
      <Menu
        open={menuOpen && !!menu}
        onOpenChange={setMenuOpen}
        onOpenChangeComplete={(open) => {
          if (open || !renameAfterMenu.current) return;
          renameAfterMenu.current = false;
          startRename();
        }}
      >
        <MenuPopup anchor={anchor ?? undefined} align="start" side="bottom" sideOffset={2}>
          <ThreadMenuItems
            items={items}
            onSelect={(id) => {
              setMenuOpen(false);
              void actions.select(id, [t]);
            }}
          />
        </MenuPopup>
      </Menu>
      {actions.dialogs}
    </header>
  );
}
