// A project's shared notes (§15.3): one rich-text document for everyone in
// the project, in the panel's Notes tab, written as in Apple Notes: a title,
// headings, lists and checklists, saved as you type. Each save is over the
// version it was edited from; if someone saved meanwhile, you pick whose
// stays rather than one being lost.
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { TaskItem, TaskList } from "@tiptap/extension-list";
import { Placeholder } from "@tiptap/extensions";
import { EditorContent, type Editor, type JSONContent, useEditor, useEditorState } from "@tiptap/react";
import StarterKit from "@tiptap/starter-kit";
import { Bold, Heading1, Heading2, Italic, List, ListChecks, ListOrdered, Pilcrow, Strikethrough, type LucideIcon } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { api, ApiError, call, errorMessage } from "@/api/client";
import { projectNotesQuery, projectsQuery } from "@/api/queries";
import { ago } from "@/lib/format";
import { useUi } from "@/lib/store";
import { Button } from "./ui/button";
import { Toggle } from "./ui/toggle";
import { Tooltip, TooltipPopup, TooltipTrigger } from "./ui/tooltip";

/** How long typing pauses before a save. */
const SAVE_AFTER_MS = 700;
/** How often others' saves are looked for while you aren't editing. */
const POLL_MS = 10_000;

const NOTES_CHANGED = "urn:anastro:problem:notes-changed";

/** The project the notes are of: the one on screen, or outside any, the one you were last in (the shell keeps it). */
export function useNotesProject() {
  const last = useUi((s) => s.lastProject);
  const projects = useQuery(projectsQuery).data ?? [];
  return projects.find((p) => p.id === last);
}

export function NotesPane() {
  const project = useNotesProject();
  if (!project) return <p className="p-4 text-sm text-muted-foreground">Open a project to see its notes.</p>;
  return <Notes key={project.id} project={project.id} name={project.name} />;
}

type Status =
  | { kind: "idle" }
  | { kind: "saving" }
  | { kind: "error"; message: string }
  | { kind: "conflict"; by: string }
  | { kind: "readonly" };

function Notes({ project, name }: { project: string; name: string }) {
  const qc = useQueryClient();
  const notes = useQuery({ ...projectNotesQuery(project), refetchInterval: POLL_MS });
  // The version the editor's content was loaded from or last saved as; edits since then aren't saved yet.
  const base = useRef<number | null>(null);
  const dirty = useRef(false);
  const edits = useRef(0);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const [status, setStatus] = useState<Status>({ kind: "idle" });
  const editorRef = useRef<Editor | null>(null);

  const save = useCallback(async () => {
    const editor = editorRef.current;
    if (!editor || base.current === null || !dirty.current) return;
    clearTimeout(timer.current);
    const at = edits.current;
    setStatus({ kind: "saving" });
    try {
      const saved = await call(
        api.PUT("/v1/projects/{project}/notes", {
          params: { path: { project } },
          body: { content: editor.getJSON() as never, version: base.current },
        }),
      );
      base.current = saved.version;
      if (edits.current === at) dirty.current = false;
      qc.setQueryData(projectNotesQuery(project).queryKey, saved);
      setStatus({ kind: "idle" });
      // Typed on while it saved: save that too.
      if (dirty.current) timer.current = setTimeout(() => void save(), SAVE_AFTER_MS);
    } catch (e) {
      if (e instanceof ApiError && e.type === NOTES_CHANGED) {
        const latest = await qc.fetchQuery({ ...projectNotesQuery(project), staleTime: 0 }).catch(() => undefined);
        setStatus({ kind: "conflict", by: latest?.updated_by ?? "Someone" });
      } else if (e instanceof ApiError && e.status === 403) {
        dirty.current = false;
        editor.setEditable(false);
        setStatus({ kind: "readonly" });
      } else {
        setStatus({ kind: "error", message: errorMessage(e) });
        timer.current = setTimeout(() => void save(), 5_000);
      }
    }
  }, [project, qc]);

  const editor = useEditor({
    extensions: [
      StarterKit.configure({ heading: { levels: [1, 2, 3] } }),
      TaskList,
      TaskItem.configure({ nested: true }),
      Placeholder.configure({ placeholder: "Jot something down…" }),
    ],
    editorProps: { attributes: { class: "notes-editor", "aria-label": `${name} notes` } },
    onUpdate: () => {
      if (base.current === null) return;
      dirty.current = true;
      edits.current += 1;
      clearTimeout(timer.current);
      timer.current = setTimeout(() => void save(), SAVE_AFTER_MS);
    },
  });
  editorRef.current = editor;

  // Load the notes, and others' saves while you aren't editing; your edits wait for a save or a choice.
  const data = notes.data;
  useEffect(() => {
    if (!editor || !data || dirty.current || data.version === base.current) return;
    editor.commands.setContent(data.content as JSONContent, { emitUpdate: false });
    base.current = data.version;
  }, [editor, data]);

  // Leaving the project or the tab: what's typed is saved.
  useEffect(
    () => () => {
      clearTimeout(timer.current);
      void save();
    },
    [save],
  );

  const keepMine = () => {
    base.current = notes.data?.version ?? base.current;
    dirty.current = true;
    void save();
  };
  const takeTheirs = () => {
    if (!editor || !notes.data) return;
    dirty.current = false;
    editor.commands.setContent(notes.data.content as JSONContent, { emitUpdate: false });
    base.current = notes.data.version;
    setStatus({ kind: "idle" });
  };

  if (notes.isError) return <p className="p-4 text-sm text-destructive-foreground">{errorMessage(notes.error)}</p>;
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="flex min-h-9 shrink-0 items-center gap-2 border-b px-3">
        {editor && status.kind !== "readonly" && <Toolbar editor={editor} />}
        <span className="ml-auto truncate text-xs text-muted-foreground" aria-live="polite">
          <SaveState status={status} updatedBy={notes.data?.updated_by} updatedAt={notes.data?.updated_at} loading={notes.isPending} />
        </span>
      </div>
      {status.kind === "conflict" && (
        <div role="alert" className="flex shrink-0 flex-wrap items-center gap-2 border-b bg-warning/8 px-3 py-2 text-xs">
          <span className="min-w-0 flex-1">{status.by} saved these notes while you were writing.</span>
          <Button size="xs" variant="outline" onClick={takeTheirs}>
            Use theirs
          </Button>
          <Button size="xs" onClick={keepMine}>
            Keep mine
          </Button>
        </div>
      )}
      <div className="min-h-0 flex-1 overflow-y-auto px-5 py-4" onClick={() => editor?.commands.focus()}>
        {notes.isPending ? null : <EditorContent editor={editor} />}
      </div>
    </div>
  );
}

function SaveState({
  status,
  updatedBy,
  updatedAt,
  loading,
}: {
  status: Status;
  updatedBy?: string | null;
  updatedAt?: string | null;
  loading: boolean;
}) {
  if (loading) return "Loading…";
  switch (status.kind) {
    case "saving":
      return "Saving…";
    case "error":
      return `Not saved: ${status.message}. Trying again…`;
    case "readonly":
      return "Read only: editors of the project change them";
    case "conflict":
      return "Not saved";
    case "idle":
      return updatedAt ? `Saved · ${updatedBy ? `${updatedBy}, ` : ""}${ago(updatedAt)}` : "Shared with the project";
  }
}

type Tool = { label: string; icon: LucideIcon; active: (e: Editor) => boolean; run: (e: Editor) => void };

const TOOLS: Tool[][] = [
  [
    { label: "Title", icon: Heading1, active: (e) => e.isActive("heading", { level: 1 }), run: (e) => e.chain().focus().toggleHeading({ level: 1 }).run() },
    { label: "Heading", icon: Heading2, active: (e) => e.isActive("heading", { level: 2 }), run: (e) => e.chain().focus().toggleHeading({ level: 2 }).run() },
    { label: "Body", icon: Pilcrow, active: (e) => e.isActive("paragraph") && !e.isActive("listItem") && !e.isActive("taskItem"), run: (e) => e.chain().focus().setParagraph().run() },
  ],
  [
    { label: "Bold", icon: Bold, active: (e) => e.isActive("bold"), run: (e) => e.chain().focus().toggleBold().run() },
    { label: "Italic", icon: Italic, active: (e) => e.isActive("italic"), run: (e) => e.chain().focus().toggleItalic().run() },
    { label: "Strikethrough", icon: Strikethrough, active: (e) => e.isActive("strike"), run: (e) => e.chain().focus().toggleStrike().run() },
  ],
  [
    { label: "Checklist", icon: ListChecks, active: (e) => e.isActive("taskList"), run: (e) => e.chain().focus().toggleTaskList().run() },
    { label: "Bulleted list", icon: List, active: (e) => e.isActive("bulletList"), run: (e) => e.chain().focus().toggleBulletList().run() },
    { label: "Numbered list", icon: ListOrdered, active: (e) => e.isActive("orderedList"), run: (e) => e.chain().focus().toggleOrderedList().run() },
  ],
];

function Toolbar({ editor }: { editor: Editor }) {
  // What the selection has, so each tool shows pressed as it changes.
  const active = useEditorState({ editor, selector: ({ editor: e }) => TOOLS.flat().map((t) => t.active(e)) });
  let i = 0;
  return (
    <div role="toolbar" aria-label="Formatting" className="flex items-center gap-2">
      {TOOLS.map((group, g) => (
        <div key={g} className="flex items-center gap-0.5">
          {group.map((t) => {
            const pressed = active[i++] ?? false;
            return (
              <Tooltip key={t.label}>
                <TooltipTrigger
                  render={
                    <Toggle
                      size="xs"
                      variant="ghost"
                      aria-label={t.label}
                      pressed={pressed}
                      onPressedChange={() => t.run(editor)}
                      // Keep the selection in the editor.
                      onMouseDown={(e) => e.preventDefault()}
                    />
                  }
                >
                  <t.icon />
                </TooltipTrigger>
                <TooltipPopup side="bottom">{t.label}</TooltipPopup>
              </Tooltip>
            );
          })}
        </div>
      ))}
    </div>
  );
}
