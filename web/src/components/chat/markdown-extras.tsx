// T3 Code's markdown extras (MIT; see THIRD_PARTY_NOTICES.md): chat/MarkdownTable.tsx,
// MarkdownDetails.tsx, MarkdownMath.tsx, MermaidDiagram.tsx and ChatMarkdown's images.
// KaTeX and Mermaid load only once a formula or a diagram shows.
import { CheckIcon, ChevronRightIcon, CopyIcon } from "lucide-react";
import { Children, type ComponentProps, isValidElement, type ReactNode, useEffect, useId, useRef, useState } from "react";
import { tableToCsv, tableToMarkdown } from "@/lib/markdown-extras";
import { useUi } from "@/lib/store";
import { notify } from "../notices";
import { Button } from "../ui/button";
import { Collapsible, CollapsiblePanel, CollapsibleTrigger } from "../ui/collapsible";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "../ui/menu";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";
import { ExpandedImageDialog, type ExpandedImages } from "./expanded-image-dialog";
import { ImageUnavailable, WorkspaceImage, workspaceImagePath } from "./workspace-image";

function useCopy() {
  const [copied, setCopied] = useState(false);
  const copy = (text: string) =>
    void (navigator.clipboard?.writeText(text) ?? Promise.reject(new Error("The clipboard isn't available.")))
      .then(() => {
        setCopied(true);
        setTimeout(() => setCopied(false), 1200);
      })
      .catch((e: Error) => notify(`Copying: ${e.message}`));
  return { copied, copy };
}

/** A table that scrolls sideways, with "Copy table" as Markdown or CSV under it. */
export function MarkdownTable({ children }: ComponentProps<"table">) {
  const box = useRef<HTMLDivElement>(null);
  const { copied, copy } = useCopy();
  const label = copied ? "Copied" : "Copy table";
  const copyAs = (format: "markdown" | "csv") => {
    const table = box.current?.querySelector("table");
    if (table) copy(format === "markdown" ? tableToMarkdown(table) : tableToCsv(table));
  };
  return (
    <div ref={box} className="my-3">
      <div className="overflow-x-auto rounded-lg border">
        <table className="w-full border-collapse text-sm">{children}</table>
      </div>
      <div data-find-ignore className="mt-0.5 -mx-1 flex items-center justify-end select-none">
        <Menu>
          <Tooltip>
            <TooltipTrigger render={<MenuTrigger render={<Button type="button" variant="ghost-muted" size="icon-xs" aria-label={label} />} />}>
              {copied ? <CheckIcon className="size-3" /> : <CopyIcon className="size-3" />}
            </TooltipTrigger>
            <TooltipPopup side="top">{label}</TooltipPopup>
          </Tooltip>
          <MenuPopup align="end">
            <MenuItem onClick={() => copyAs("markdown")}>Copy as Markdown</MenuItem>
            <MenuItem onClick={() => copyAs("csv")}>Copy as CSV</MenuItem>
          </MenuPopup>
        </Menu>
      </div>
    </div>
  );
}

/** A `<details>` block, closed to its summary until you open it. */
export function MarkdownDetails({ children, open = false }: Pick<ComponentProps<"details">, "children" | "open">) {
  const [isOpen, setIsOpen] = useState(!!open);
  const nodes = Children.toArray(children);
  const at = nodes.findIndex((n) => isValidElement(n) && n.type === "summary");
  const summary = at >= 0 && isValidElement<{ children?: ReactNode }>(nodes[at]) ? nodes[at].props.children : "Details";
  return (
    <div className="my-2 border-y border-border/60">
      <Collapsible open={isOpen} onOpenChange={setIsOpen}>
        <CollapsibleTrigger className="flex w-full items-center gap-2 py-2 text-left text-sm font-medium text-foreground data-panel-open:[&_svg]:rotate-90">
          <ChevronRightIcon className="size-4 shrink-0 text-muted-foreground transition-transform" aria-hidden />
          <span>{summary}</span>
        </CollapsibleTrigger>
        <CollapsiblePanel>
          <div className="ps-6 pb-3 text-foreground/90">{nodes.filter((_, i) => i !== at)}</div>
        </CollapsiblePanel>
      </Collapsible>
    </div>
  );
}

/** An image in an answer, which opens full size. */
export function MarkdownImage({ src, alt }: { src?: string; alt?: string }) {
  if (!src) return null;
  const name = alt || "Image";
  const path = workspaceImagePath(src);
  if (path) return <WorkspaceImage path={path} name={name}>{(url) => <ImagePreview key={url} src={url} name={name} />}</WorkspaceImage>;
  if (!/^https?:\/\//i.test(src)) return <ImageUnavailable name={name} />;
  return <ImagePreview key={src} src={src} name={name} />;
}

function ImagePreview({ src, name }: { src: string; name: string }) {
  const [preview, setPreview] = useState<ExpandedImages | null>(null);
  const [failed, setFailed] = useState(false);
  if (failed) return <ImageUnavailable name={name} />;
  return (
    <>
      <button type="button" className="inline-block max-w-full cursor-zoom-in align-middle" aria-label={`Preview ${name}`} onClick={(e) => {
        const images = [...(e.currentTarget.closest(".chat-markdown")?.querySelectorAll<HTMLImageElement>("img[data-chat-image]") ?? [])].map((img) => ({ src: img.currentSrc || img.src, name: img.alt || "Image" }));
        const index = images.findIndex((image) => image.src === src);
        setPreview(index < 0 ? { images: [{ src, name }], index: 0 } : { images, index });
      }}>
        <img data-chat-image src={src} alt={name} loading="lazy" decoding="async" onError={() => setFailed(true)} className="h-auto max-h-[30rem] w-auto max-w-full rounded-lg border border-border/60 object-contain" />
      </button>
      {preview && <ExpandedImageDialog preview={preview} onClose={() => setPreview(null)} />}
    </>
  );
}

let katex: Promise<typeof import("./math-typeset")> | undefined;

/** A formula: its TeX until KaTeX loads, and when KaTeX can't parse it. */
export function MarkdownMath({ tex, display }: { tex: string; display: boolean }) {
  const [html, setHtml] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    void (katex ??= import("./math-typeset")).then((m) => live && setHtml(m.typeset(tex.trim(), display)));
    return () => {
      live = false;
    };
  }, [tex, display]);
  const source = display ? `\\[\n${tex.trim()}\n\\]` : `\\(${tex.trim()}\\)`;
  const body = html ? <span dangerouslySetInnerHTML={{ __html: html }} /> : <span className="whitespace-pre-wrap">{source}</span>;
  return display ? (
    <span role="group" aria-label="Display equation" className="my-2.5 block max-w-full overflow-x-auto">
      {body}
    </span>
  ) : (
    <span role="group" aria-label="Inline equation" className="inline-block max-w-full overflow-x-auto align-middle">
      {body}
    </span>
  );
}

let mermaid: Promise<typeof import("mermaid").default> | undefined;
let rendering = Promise.resolve();

/** A Mermaid diagram, drawn once Mermaid loads; `failed` when it can't draw it. */
export function MermaidDiagram({ code, onFailed }: { code: string; onFailed(): void }) {
  const theme = useUi((s) => s.theme);
  const id = `mermaid-${useId().replace(/[^\w-]/g, "")}`;
  const [svg, setSvg] = useState<string | null>(null);
  const failed = useRef(onFailed);
  failed.current = onFailed;
  useEffect(() => {
    let live = true;
    // Mermaid draws one diagram at a time.
    rendering = rendering.then(async () => {
      try {
        const m = await (mermaid ??= import("mermaid").then((x) => x.default));
        m.initialize({ startOnLoad: false, securityLevel: "strict", theme: theme === "dark" ? "dark" : "default" });
        const out = await m.render(id, code);
        if (live) setSvg(out.svg);
      } catch {
        if (live) failed.current();
      }
    });
    return () => {
      live = false;
    };
  }, [code, theme, id]);
  if (!svg) return <div className="p-3 text-xs text-muted-foreground">Drawing the diagram…</div>;
  return <div role="img" aria-label="Diagram" className="flex justify-center overflow-x-auto p-3 [&_svg]:h-auto [&_svg]:max-w-full" dangerouslySetInnerHTML={{ __html: svg }} />;
}
