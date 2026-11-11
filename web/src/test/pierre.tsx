// Stand-ins for Pierre's views, which draw into shadow roots, workers and
// canvases jsdom lacks: `vi.mock("@pierre/diffs/react", () => import("@/test/pierre").then((m) => m.diffsReact))`.
import type { CodeViewItem } from "@pierre/diffs";
import { Fragment, type ReactNode, type Ref, useImperativeHandle, useState, useSyncExternalStore } from "react";

type Item = CodeViewItem<unknown>;

type CodeViewProps = {
  items: Item[];
  className?: string;
  options?: Record<string, unknown>;
  renderHeaderPrefix?(item: Item): ReactNode;
  renderHeaderFilenameSuffix?(item: Item): ReactNode;
  renderCodeViewFooter?(): ReactNode;
  renderAnnotation?(annotation: unknown, file: unknown, item: Item): ReactNode;
  onItemEditChange?(event: { file: { name: string; contents: string } }, item: Item): void;
  selectedLines?: { id: string; range: { start: number; end: number } } | null;
  ref?: Ref<unknown>;
};

/** Where every code view was asked to scroll, latest last. */
export const scrolls: unknown[] = [];

/** The latest code view's options, to call its callbacks as a pointer would. */
export const codeView: { options?: Record<string, unknown>; items: Item[] } = { items: [] };

/** Press and let go of the gutter's utility over `range` in item `id`, as the latest code view has it. */
export function gutterUtility(id: string, range: { start: number; end: number; side?: string; endSide?: string }) {
  const item = codeView.items.find((i) => i.id === id);
  (codeView.options?.onGutterUtilityClick as (r: unknown, c: unknown) => void)(range, { item });
}

/**
 * Each file as a header (prefix, `data-title`, suffix) and, unless collapsed,
 * its hunks' lines and annotations; then the footer. Its handle records `scrollTo`.
 */
function CodeView({
  items,
  options,
  renderHeaderPrefix,
  renderHeaderFilenameSuffix,
  renderCodeViewFooter,
  renderAnnotation,
  onItemEditChange,
  selectedLines,
  ref,
}: CodeViewProps) {
  useImperativeHandle(ref, () => ({
    getInstance: () => ({}),
    getItem: (id: string) => items.find((i) => i.id === id),
    scrollTo: (target: unknown) => scrolls.push(target),
  }));
  codeView.options = options;
  codeView.items = items;
  const annotations = (item: Item) =>
    item.annotations?.map((a, i) => (
      <div key={i} data-testid="annotation" data-line={a.lineNumber}>
        {renderAnnotation?.(a, item.type === "diff" ? item.fileDiff : item.file, item)}
      </div>
    ));
  return (
    <div
      data-testid="code-view"
      data-diff-style={String(options?.diffStyle)}
      data-overflow={String(options?.overflow)}
      data-selected-lines={selectedLines ? `${selectedLines.range.start}-${selectedLines.range.end}` : undefined}
    >
      {items.map((item) =>
        item.type === "diff" ? (
          <section key={item.id} data-testid="diff-file">
            <div data-diffs-header>
              {renderHeaderPrefix?.(item)}
              <span data-title>{item.fileDiff.name}</span>
              <span data-change-type>{item.fileDiff.type}</span>
              {renderHeaderFilenameSuffix?.(item)}
            </div>
            {!item.collapsed && (
              <>
                <pre data-testid="diff-body">{item.fileDiff.additionLines.join("")}</pre>
                {annotations(item)}
              </>
            )}
          </section>
        ) : (
          <Fragment key={item.id}>
            {item.edit ? (
              // An item in edit mode: its text, changed as typed.
              <textarea
                aria-label={`Edit ${item.file.name}`}
                defaultValue={item.file.contents}
                onChange={(e) => onItemEditChange?.({ file: { ...item.file, contents: e.target.value } }, item)}
              />
            ) : (
              <pre data-testid="source-preview" data-name={item.file.name}>
                {item.file.contents}
              </pre>
            )}
            {annotations(item)}
          </Fragment>
        ),
      )}
      {renderCodeViewFooter?.()}
    </div>
  );
}

const Pass = ({ children }: { children?: ReactNode }) => <>{children}</>;

export const diffsReact = { CodeView, WorkerPoolContextProvider: Pass, EditProvider: Pass };

export const diffsEdit = { Editor: class {} };

export const diffsWorker = { default: class {} };

type TreeOptions = {
  onSelectionChange?(paths: readonly string[]): void;
  composition?: { contextMenu?: { onOpen?(item: { kind: string; name: string; path: string }, context: unknown): void } };
};

/** Enough of Pierre's tree model for the panels: paths, expansion, selection, a subscription. */
export class FakeTree {
  paths: string[] = [];
  status: unknown;
  selected: string[] = [];
  expanded = new Set<string>();
  version = 0;
  private listeners = new Set<() => void>();
  constructor(readonly options: TreeOptions) {}
  private emit() {
    this.version += 1;
    for (const l of [...this.listeners]) l();
  }
  resetPaths(paths: readonly string[]) {
    this.paths = [...paths];
    this.emit();
  }
  batch(ops: { type: string; path: string; recursive?: boolean }[]) {
    for (const op of ops) {
      if (op.type === "add") this.paths.push(op.path);
      else this.paths = this.paths.filter((p) => p !== op.path && !(op.recursive && p.startsWith(op.path)));
    }
    this.emit();
  }
  setGitStatus(status: unknown) {
    this.status = status;
  }
  setIcons() {}
  setComposition() {}
  getComposition() {
    return undefined;
  }
  getItem(path: string) {
    if (!this.paths.includes(path)) return null;
    const dir = path.endsWith("/");
    return {
      isDirectory: () => dir,
      isExpanded: () => this.expanded.has(path),
      expand: () => {
        this.expanded.add(path);
        this.emit();
      },
      collapse: () => {
        this.expanded.delete(path);
        this.emit();
      },
      select: () => {
        this.selected = [path];
        this.options.onSelectionChange?.(this.selected);
        this.emit();
      },
      deselect: () => {
        this.selected = this.selected.filter((p) => p !== path);
      },
    };
  }
  getSelectedPaths() {
    return this.selected;
  }
  subscribe(fn: () => void) {
    this.listeners.add(fn);
    return () => this.listeners.delete(fn);
  }
  search = "";
  isSearchOpen() {
    return this.search !== "";
  }
  setSearch(value: string) {
    this.search = value;
    this.emit();
  }
  scrollToPath() {}
  closeSearch() {
    this.setSearch("");
  }
}

function useFileTree(options: TreeOptions) {
  const [model] = useState(() => new FakeTree(options));
  return { model };
}

function useVersion(model: FakeTree) {
  return useSyncExternalStore(
    (fn) => model.subscribe(fn) as () => void,
    () => model.version,
  );
}

function useFileTreeSelector<T>(model: FakeTree, select: (m: FakeTree) => T): T {
  useVersion(model);
  return select(model);
}

/** Matches are the paths whose name contains the search, ignoring case. */
function useFileTreeSearch(model: FakeTree) {
  useVersion(model);
  const q = model.search.toLowerCase();
  const name = (p: string) => p.replace(/\/$/, "").split("/").at(-1)!.toLowerCase();
  return {
    value: model.search,
    matchingPaths: q ? model.paths.filter((p) => name(p).includes(q)) : [],
    isOpen: model.isSearchOpen(),
    close: () => model.closeSearch(),
    setValue: (v: string) => model.setSearch(v),
    open() {},
    focusNextMatch() {},
    focusPreviousMatch() {},
  };
}

/** The tree's paths as buttons: a directory opens or closes, a file is selected; a right click opens its menu. */
function FileTree({ model, "aria-label": label }: { model: FakeTree; "aria-label"?: string }) {
  useVersion(model);
  const onOpen = model.options.composition?.contextMenu?.onOpen;
  return (
    <div role="tree" aria-label={label}>
      {model.paths.map((p) => (
        <button
          key={p}
          type="button"
          role="treeitem"
          draggable
          data-item-path={p}
          onContextMenu={(e) => {
            if (!onOpen) return;
            e.preventDefault();
            const rect = e.currentTarget.getBoundingClientRect();
            onOpen(
              { kind: p.endsWith("/") ? "directory" : "file", name: p.replace(/\/$/, "").split("/").at(-1)!, path: p },
              { anchorElement: e.currentTarget, anchorRect: rect, close() {}, restoreFocus() {} },
            );
          }}
          aria-expanded={p.endsWith("/") ? model.expanded.has(p) : undefined}
          aria-selected={model.selected.includes(p)}
          onClick={() => {
            const item = model.getItem(p)!;
            if (!p.endsWith("/")) item.select();
            else if (item.isExpanded()) item.collapse();
            else item.expand();
          }}
        >
          {p}
        </button>
      ))}
    </div>
  );
}

export const treesReact = { FileTree, useFileTree, useFileTreeSelector, useFileTreeSearch };
