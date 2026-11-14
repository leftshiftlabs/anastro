// A project's shared notes (§15.3): one rich-text document for everyone in
// the project, in the panel's Notes tab, written as in Apple Notes (a title,
// headings, lists and checklists) and edited live: what each person types
// shows for the others as they type it, with their cursor and name. The
// document is Yjs (TipTap's collaboration extension), synced with apid over a
// WebSocket; edits made while it's away sync when it's back. Whether the
// project's agents may read them is a switch here, off until someone turns it on.
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import Collaboration from "@tiptap/extension-collaboration";
import CollaborationCaret from "@tiptap/extension-collaboration-caret";
import { TaskItem, TaskList } from "@tiptap/extension-list";
import { Placeholder } from "@tiptap/extensions";
import { EditorContent, type Editor, useEditor, useEditorState } from "@tiptap/react";
import StarterKit from "@tiptap/starter-kit";
import { Bold, Heading1, Heading2, Italic, List, ListChecks, ListOrdered, Pilcrow, Strikethrough, type LucideIcon } from "lucide-react";
import { useEffect, useState } from "react";
import { WebsocketProvider } from "y-websocket";
import * as Y from "yjs";
import { api, call, errorMessage } from "@/api/client";
import { projectNotesQuery, projectsQuery, whoamiQuery } from "@/api/queries";
import { sensitiveAccountQueryParameters } from "@/lib/account-generation";
import { useUi } from "@/lib/store";
import { notify } from "./notices";
import { Switch } from "./ui/switch";
import { Toggle } from "./ui/toggle";
import { Tooltip, TooltipPopup, TooltipTrigger } from "./ui/tooltip";

/** The project the notes are of: the one on screen, or outside any, the one you were last in (the shell keeps it). */
export function useNotesProject() {
  const last = useUi((s) => s.lastProject);
  const projects = useQuery(projectsQuery).data ?? [];
  return projects.find((p) => p.id === last);
}

export function NotesPane() {
  const project = useNotesProject();
  if (!project) return <p className="p-4 text-sm text-muted-foreground">Open a project to see its notes.</p>;
  return <Notes key={project.id} project={project.id} name={project.display_name} />;
}

/** A person's colour for their cursor, the same wherever they're seen. */
export function colorOf(name: string): string {
  let h = 0;
  for (const c of name) h = (h * 31 + c.charCodeAt(0)) >>> 0;
  return `hsl(${h % 360} 70% 45%)`;
}

type Connection = "connecting" | "connected" | "disconnected";

/** The document and its connection to apid, for as long as the notes are open. */
function useLive(project: string) {
  const [live] = useState(() => {
    const doc = new Y.Doc();
    const base = `${window.location.origin.replace(/^http/, "ws")}/v1/projects/${project}/notes`;
    const provider = new WebsocketProvider(base, "live", doc, { params: sensitiveAccountQueryParameters() });
    return { doc, provider };
  });
  const [connection, setConnection] = useState<Connection>("connecting");
  const [synced, setSynced] = useState(false);
  const [here, setHere] = useState(1);
  useEffect(() => {
    const { provider, doc } = live;
    const onStatus = ({ status }: { status: Connection }) => setConnection(status);
    const onSync = (s: boolean) => setSynced(s);
    const onPeers = () => setHere(Math.max(1, provider.awareness.getStates().size));
    provider.on("status", onStatus);
    provider.on("sync", onSync);
    provider.awareness.on("change", onPeers);
    return () => {
      provider.off("status", onStatus);
      provider.off("sync", onSync);
      provider.awareness.off("change", onPeers);
      provider.destroy();
      doc.destroy();
    };
  }, [live]);
  return { ...live, connection, synced, here };
}

function Notes({ project, name }: { project: string; name: string }) {
  const qc = useQueryClient();
  const notes = useQuery(projectNotesQuery(project));
  const me = useQuery(whoamiQuery).data;
  const { doc, provider, connection, synced, here } = useLive(project);
  const canEdit = notes.data?.can_edit ?? false;
  const user = me && "name" in me ? String(me.name) : "Someone";

  const editor = useEditor(
    {
      extensions: [
        // Undo is the collaboration extension's: your own edits, not everyone's.
        StarterKit.configure({ heading: { levels: [1, 2, 3] }, undoRedo: false }),
        TaskList,
        TaskItem.configure({ nested: true }),
        Placeholder.configure({ placeholder: "Jot something down…" }),
        Collaboration.configure({ document: doc }),
        CollaborationCaret.configure({ provider, user: { name: user, color: colorOf(user) } }),
      ],
      editable: false,
      editorProps: { attributes: { class: "notes-editor", "aria-label": `${name} notes` } },
    },
    [user],
  );
  // Editable once it has the document, by editors.
  useEffect(() => {
    editor?.setEditable(canEdit && synced);
  }, [editor, canEdit, synced]);

  const access = useMutation({
    mutationFn: (on: boolean) =>
      call(api.PATCH("/v1/projects/{project}/notes", { params: { path: { project } }, body: { agent_access: on } })),
    onSuccess: () => void qc.invalidateQueries({ queryKey: projectNotesQuery(project).queryKey }),
    onError: (e) => notify(`Changing who reads the notes: ${errorMessage(e)}`),
  });

  if (notes.isError) return <p className="p-4 text-sm text-destructive-foreground">{errorMessage(notes.error)}</p>;
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="flex min-h-9 shrink-0 items-center gap-2 overflow-x-auto overscroll-x-contain border-b px-3">
        {editor && canEdit && <Toolbar editor={editor} />}
        <span className="ml-auto truncate text-xs text-muted-foreground" aria-live="polite" data-testid="notes-connection">
          {connection === "connected"
            ? here > 1
              ? `Live · ${here} here`
              : "Live"
            : connection === "connecting"
              ? "Connecting…"
              : "Offline: your edits sync when it's back"}
          {!canEdit && notes.isSuccess && " · read only"}
        </span>
      </div>
      <div className="flex shrink-0 items-center gap-2 border-b px-3 py-1.5 text-xs text-muted-foreground">
        <Switch
          aria-label="Agents can read these notes"
          checked={notes.data?.agent_access ?? false}
          disabled={!canEdit || access.isPending}
          onCheckedChange={(on) => access.mutate(on)}
        />
        <span>Agents can read these notes</span>
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto px-5 py-4" onClick={() => editor?.commands.focus()}>
        <EditorContent editor={editor} />
      </div>
    </div>
  );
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
    <div role="toolbar" aria-label="Formatting" className="flex shrink-0 items-center gap-2">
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
