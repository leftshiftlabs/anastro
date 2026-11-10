// Pierre's diff, file and tree views styled as T3 Code styles them (MIT; see
// THIRD_PARTY_NOTICES.md): components/diffs/StyledDiffCodeView.tsx,
// components/files/ReadOnlySourcePreview.tsx, DiffWorkerPoolProvider.tsx and pierre-tree-theme.ts.
import type { HighlighterTypes } from "@pierre/diffs";
import {
  CodeView,
  type CodeViewHandle,
  type CodeViewProps,
  type ControlledCodeViewProps,
  WorkerPoolContextProvider,
} from "@pierre/diffs/react";
import DiffsWorker from "@pierre/diffs/worker/worker.js?worker";
import type { FileTreeIcons } from "@pierre/trees";
import type { CSSProperties, ReactNode, Ref } from "react";
import { DIFF_SURFACE_THEME_UNSAFE_CSS, DIFF_THEMES } from "@/lib/diff-rendering";
import { useUi } from "@/lib/store";

/**
 * Highlights' hand-written lexers tokenize large files much faster than
 * Shiki; only one highlighter type can be active per thread, so every
 * creation site passes this.
 */
export const PREFERRED_HIGHLIGHTER: HighlighterTypes = "highlights";

const poolSize = () => {
  const cores = typeof navigator === "undefined" ? 4 : Math.max(1, navigator.hardwareConcurrency || 4);
  return Math.max(2, Math.min(6, Math.floor(cores / 2)));
};

/** Highlighting off the main thread, in one pool for the app; both themes, so switching needs no new one. */
export function DiffWorkerPool({ children }: { children: ReactNode }) {
  return (
    <WorkerPoolContextProvider
      poolOptions={{ workerFactory: () => new DiffsWorker(), poolSize: poolSize(), totalASTLRUCacheSize: 240 }}
      highlighterOptions={{
        theme: DIFF_THEMES,
        preferredHighlighter: PREFERRED_HIGHLIGHTER,
        tokenizeMaxLineLength: 1_000,
        useTokenTransformer: true,
      }}
    >
      {children}
    </WorkerPoolContextProvider>
  );
}

export const DIFF_VIEW_UNSAFE_CSS = `${DIFF_SURFACE_THEME_UNSAFE_CSS}
/* A 1fr track's automatic minimum grows with the currently mounted lines. In split
   wrap mode that shifts width between columns, rewraps rows and makes the virtualizer
   repeatedly correct the scroll position. Keep both code columns at the same width. */
[data-diff-type="split"][data-overflow="wrap"] {
  --diffs-code-grid: var(--diffs-grid-number-column-width) minmax(0, 1fr);
}

/* Translucent find matches keep the syntax colours under them. */
:host {
  --diffs-bg-search-match-override: light-dark(#ff963288, #ff963266);
  --diffs-bg-search-match-current-override: color-mix(
    in lab,
    var(--diffs-modified-base) 45%,
    transparent
  );
  --diffs-fg-search-match-override: currentColor;
}

[data-file-info] {
  background-color: var(--code-background) !important;
  border-block-color: transparent !important;
  color: var(--code-foreground) !important;
}

[data-diffs-header] {
  position: sticky !important;
  top: 0;
  z-index: 4;
  background-color: var(--code-background) !important;
  border-bottom-color: transparent !important;
  align-items: center !important;
  font-family: var(--font-sans) !important;
  font-size: 12px !important;
  line-height: 1 !important;
  /* Collapsed items are never remeasured: the painted header must match diffHeaderHeight.
     Center controls in that height instead of adding padding to their intrinsic height. */
  height: 32px !important;
  min-height: 32px !important;
  padding-block: 0 !important;
  padding-inline: 8px 12px !important;
}

[data-diffs-header]:hover {
  /* A native scrollbar gutter cannot be painted by descendants. Use an inset edge cue instead
     of a full-width band that would look accidentally clipped at the gutter. */
  background-color: var(--code-background) !important;
  box-shadow: inset 3px 0 color-mix(in srgb, var(--code-foreground) 24%, transparent);
}

/* Hunk separators are the way to the unchanged lines between hunks. They keep the library's
   layout, with the expand button in its own cell, but sit one step off the code surface so they
   read as quiet controls; hover brings them forward. */
:is([data-separator="line-info"], [data-separator="line-info-basic"]) {
  /* Exact and margin-free: the virtualizer places rows from hunkSeparatorHeight below. */
  height: 24px !important;
  margin-block: 0 !important;
  --diffs-bg-separator: color-mix(in srgb, var(--code-background) 97%, var(--code-foreground));
}

:is([data-separator="line-info"], [data-separator="line-info-basic"]) [data-separator-content] {
  color: color-mix(in srgb, var(--code-foreground) 50%, var(--code-background)) !important;
  font-family: var(--font-sans) !important;
  font-size: 11px !important;
  text-decoration: none !important;
}

:is([data-separator="line-info"], [data-separator="line-info-basic"]) [data-expand-button] {
  color: color-mix(in srgb, var(--code-foreground) 50%, var(--code-background)) !important;
}

:is([data-separator="line-info"], [data-separator="line-info-basic"])[data-expand-index]
  :is([data-separator-content], [data-expand-button]):hover {
  color: var(--code-foreground) !important;
  background-color: color-mix(
    in srgb,
    var(--code-background) 92%,
    var(--code-foreground)
  ) !important;
}

[data-diffs-header] [data-header-content] {
  align-items: center !important;
  line-height: 1 !important;
}

/* Pierre clips file names with overflow: hidden for its start ellipsis. A 1em line box cuts off
   descenders; give the clipped names room inside the fixed-height header. */
[data-diffs-header] :is([data-title], [data-prev-name]) {
  line-height: 16px !important;
}

[data-diffs-header] [data-metadata] {
  align-items: center !important;
  line-height: 1 !important;
  font-variant-numeric: tabular-nums;
}

[data-diffs-header] [data-additions-count],
[data-diffs-header] [data-deletions-count] {
  font-family: var(--font-mono) !important;
  font-size: 11px !important;
  font-variant-numeric: tabular-nums;
  line-height: 1 !important;
}

[data-diffs-header] [data-change-icon],
[data-diffs-header] [data-rename-icon] {
  display: block;
  flex-shrink: 0;
}

[data-title] {
  cursor: pointer;
  transition: color 120ms ease;
  font-family: var(--font-sans) !important;
}

[data-title]:hover {
  color: color-mix(in srgb, var(--code-foreground) 84%, var(--primary)) !important;
}

/* Expanding a file mounts its body all at once; ease it in. Appearance only: the viewer owns
   geometry, so height cannot animate. */
[data-diff],
[data-file] {
  transition: opacity 200ms ease-out;
}

@starting-style {
  [data-diff],
  [data-file] {
    opacity: 0;
  }
}

@media (prefers-reduced-motion: reduce) {
  [data-diff],
  [data-file] {
    transition: none;
  }
}
`;

export type StyledDiffCodeViewOptions = Omit<
  NonNullable<CodeViewProps<undefined, undefined>["options"]>,
  "unsafeCSS" | "itemMetrics" | "layout"
>;

type StyledDiffCodeViewProps = Omit<ControlledCodeViewProps<undefined, undefined>, "options"> & {
  readonly options?: StyledDiffCodeViewOptions;
  readonly viewerRef?: Ref<CodeViewHandle<undefined, undefined>>;
};

/** Pierre's multi-file view with T3 Code's surface, header and separator metrics. */
export function StyledDiffCodeView({ options, viewerRef, className, ...props }: StyledDiffCodeViewProps) {
  return (
    <DiffWorkerPool>
      <CodeView
        {...props}
        {...(viewerRef ? { ref: viewerRef } : {})}
        className={`diff-render-surface [--code-background:var(--background)] outline-none ${className ?? ""}`}
        options={{
          ...options,
          unsafeCSS: DIFF_VIEW_UNSAFE_CSS,
          itemMetrics: {
            diffHeaderHeight: 32,
            hunkSeparatorHeight: 24,
            // Zero both spacing and paddingTop; Pierre's expanded-file fallback otherwise adds an 8px header gap.
            spacing: 0,
            paddingTop: 0,
            // Include Pierre's 8px --diffs-gap-fallback in metrics or each expanded file loses a scrollable row.
            paddingBottom: 8,
          },
          layout: { paddingTop: 0, paddingBottom: 0, gap: 0 },
        }}
      />
    </DiffWorkerPool>
  );
}

const SOURCE_PREVIEW_UNSAFE_CSS = `${DIFF_SURFACE_THEME_UNSAFE_CSS}
  diffs-container {
    --diffs-bg: var(--code-background, var(--background)) !important;
    --diffs-light-bg: var(--code-background, var(--background)) !important;
    --diffs-dark-bg: var(--code-background, var(--background)) !important;
    background-color: var(--code-background, var(--background)) !important;
    color: var(--code-foreground, var(--foreground)) !important;
  }
`;

/**
 * A file's text, highlighted and virtualized, read-only. T3 Code puts a
 * `File` in a `Virtualizer`; here it's the diff's `CodeView` with one file,
 * whose scrolling holds steady while highlighting lands.
 */
export function ReadOnlySourcePreview(props: { name: string; text: string; cacheKey?: string; wordWrap: boolean }) {
  const theme = useUi((s) => s.theme);
  return (
    <DiffWorkerPool>
      <CodeView
        key={`${props.name}:${props.text.length}`}
        className="file-preview-virtualizer min-h-0 flex-1 overflow-auto [--code-background:var(--background)] outline-none"
        items={[
          {
            id: props.name,
            type: "file",
            file: { name: props.name, contents: props.text, ...(props.cacheKey ? { cacheKey: props.cacheKey } : {}) },
          },
        ]}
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
    </DiffWorkerPool>
  );
}

export const PIERRE_TREE_UNSAFE_CSS = `
  :host {
    --trees-bg-override: transparent;
    --trees-selected-bg-override: color-mix(in srgb, currentColor 12%, transparent);
    --trees-hover-bg-override: color-mix(in srgb, currentColor 7%, transparent);
    --trees-border-color-override: color-mix(in srgb, currentColor 14%, transparent);
    --trees-font-family-override: var(--font-sans);
    --trees-font-size-override: 0.75rem;
  }
  [data-truncate-content='visible'] { overflow: hidden; text-overflow: ellipsis; }
  [data-truncate-marker] { display: none; }
  button[data-type='item'], button[data-type='item']::before { border-radius: var(--radius-md); }
  svg[data-icon-name='tree-icon-loading'] { opacity: 0.6; }
  @media (prefers-reduced-motion: no-preference) {
    svg[data-icon-name='tree-icon-loading'] { animation: tree-spin 1s linear infinite; }
  }
  @keyframes tree-spin { to { transform: rotate(360deg); } }
`;

export function pierreTreeStyle(colorScheme: "light" | "dark"): CSSProperties {
  return { colorScheme, ["--trees-fg-override" as string]: "var(--contrast-foreground)" };
}

export const PIERRE_TREE_ICONS = {
  set: "complete",
  colored: true,
  spriteSheet: `<svg xmlns="http://www.w3.org/2000/svg" width="0" height="0" aria-hidden="true">
  <!-- Lucide Loader Circle icon, ISC license. -->
  <symbol id="tree-icon-loading" viewBox="0 0 24 24">
    <path fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" d="M21 12a9 9 0 1 1-6.219-8.56" />
  </symbol>
</svg>`,
  byFileName: {
    "package.json": "file-tree-builtin-npm",
    "tsconfig.json": "file-tree-builtin-typescript",
  },
} satisfies FileTreeIcons;
