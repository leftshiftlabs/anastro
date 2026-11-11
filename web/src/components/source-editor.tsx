// T3 Code's EditableFileSurface (MIT; see THIRD_PARTY_NOTICES.md):
// components/files/FilePreviewPanel.tsx, Pierre's editor on a file. Loaded
// only once a file is edited.
import { Editor, type EditorFactory } from "@pierre/diffs/edit";
import { CodeView, type CodeViewItem, EditProvider } from "@pierre/diffs/react";
import { useState } from "react";
import { DIFF_THEMES } from "@/lib/diff-rendering";
import { useUi } from "@/lib/store";
import { DiffWorkerPool, PREFERRED_HIGHLIGHTER, SOURCE_PREVIEW_UNSAFE_CSS } from "./pierre";

const createEditor: EditorFactory<undefined, undefined> = (type, options, key) => new Editor(type, options, key);

/** A file's text, editable; what it holds goes to `onChange`. A new `text` needs a new `key`. */
export default function SourceEditor(props: { name: string; text: string; wordWrap: boolean; onChange: (text: string) => void }) {
  const theme = useUi((s) => s.theme);
  // The editor owns the text from here on: the item never changes under it.
  const [item] = useState<CodeViewItem<undefined>>(() => ({
    id: props.name,
    type: "file",
    file: { name: props.name, contents: props.text },
    edit: true,
  }));
  return (
    <DiffWorkerPool>
      <EditProvider createEditor={createEditor}>
        <CodeView
          className="file-preview-virtualizer min-h-0 flex-1 overflow-auto [--code-background:var(--background)] outline-none"
          items={[item]}
          onItemEditChange={(e) => props.onChange(e.file.contents)}
          options={{
            disableFileHeader: true,
            overflow: props.wordWrap ? "wrap" : "scroll",
            theme: DIFF_THEMES,
            preferredHighlighter: PREFERRED_HIGHLIGHTER,
            themeType: theme,
            unsafeCSS: SOURCE_PREVIEW_UNSAFE_CSS,
            itemMetrics: { spacing: 0, paddingTop: 0, paddingBottom: 8 },
            layout: { paddingTop: 0, paddingBottom: 0, gap: 0 },
          }}
        />
      </EditProvider>
    </DiffWorkerPool>
  );
}
