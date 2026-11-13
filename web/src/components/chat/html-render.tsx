// Interactive documents like T3 Code's HtmlRenderFrame, kept outside the work fold.
import { CodeIcon, DownloadIcon, Maximize2Icon } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { HTML_THEME_VARS, htmlDocument, type HtmlRender } from "@/lib/html-render";
import { Button } from "../ui/button";
import { Dialog, DialogPopup, DialogTitle } from "../ui/dialog";

function DocumentFrame({ page, expanded = false, onClose }: { page: HtmlRender; expanded?: boolean; onClose?(): void }) {
  const frame = useRef<HTMLIFrameElement>(null);
  const [height, setHeight] = useState(page.height);
  const srcDoc = useMemo(() => htmlDocument(page.html), [page.html]);
  const syncTheme = () => {
    const styles = getComputedStyle(document.documentElement);
    const variables = Object.fromEntries(HTML_THEME_VARS.map((name) => [`--${name}`, styles.getPropertyValue(`--${name}`).trim()]).filter(([, value]) => value));
    frame.current?.contentWindow?.postMessage({ type: "anastro:theme", variables, dark: document.documentElement.classList.contains("dark") }, "*");
  };
  useEffect(() => {
    const observer = new MutationObserver(syncTheme);
    observer.observe(document.documentElement, { attributes: true, attributeFilter: ["class", "style"] });
    syncTheme();
    return () => observer.disconnect();
  }, []);
  useEffect(() => {
    const measure = (e: MessageEvent) => {
      if (e.source !== frame.current?.contentWindow) return;
      if (e.data?.type === "anastro:escape") { onClose?.(); return; }
      if (e.data?.type !== "anastro:height") return;
      const value = e.data.height;
      if (typeof value === "number" && Number.isFinite(value) && value > 0) setHeight(Math.max(80, Math.min(page.height, Math.ceil(value))));
    };
    window.addEventListener("message", measure);
    return () => window.removeEventListener("message", measure);
  }, [page.height, onClose]);
  return <iframe ref={frame} title={page.title} srcDoc={srcDoc} sandbox="allow-scripts" referrerPolicy="no-referrer" onLoad={syncTheme} className="block w-full border-0" style={{ height: expanded ? "100%" : height }} />;
}

export function HtmlRenderView({ page }: { page: HtmlRender }) {
  const [expanded, setExpanded] = useState(false);
  const [source, setSource] = useState(false);
  const download = () => {
    const url = URL.createObjectURL(new Blob([page.html], { type: "text/html" }));
    const a = document.createElement("a");
    a.href = url;
    a.download = `${page.title.replace(/[^\p{L}\p{N}_-]+/gu, "-").slice(0, 80) || "visualization"}.html`;
    a.click();
    setTimeout(() => URL.revokeObjectURL(url), 0);
  };
  return (
    <section aria-label={page.title} className="group/html min-w-0">
      <div data-find-ignore className="mb-1 flex items-center justify-end gap-1 text-muted-foreground">
        <span className="mr-auto truncate text-xs">{page.title}</span>
        <Button variant="ghost-muted" size="icon-xs" aria-label={source ? "Show preview" : "Show HTML source"} title={source ? "Show preview" : "Show HTML source"} onClick={() => setSource(!source)}><CodeIcon /></Button>
        <Button variant="ghost-muted" size="icon-xs" aria-label="Download HTML" title="Download HTML" onClick={download}><DownloadIcon /></Button>
        <Button variant="ghost-muted" size="icon-xs" aria-label="Expand preview" title="Expand preview" onClick={() => setExpanded(true)}><Maximize2Icon /></Button>
      </div>
      <div hidden={source}><DocumentFrame page={page} /></div>
      {source && <pre className="max-h-96 overflow-auto rounded-lg border bg-secondary p-3 font-mono text-xs whitespace-pre-wrap break-words">{page.html}</pre>}
      {expanded && <Dialog open onOpenChange={(open) => !open && setExpanded(false)}><DialogPopup className="flex h-[90dvh] w-[94vw] max-w-[94vw] flex-col p-4"><DialogTitle className="shrink-0 pr-8 text-sm">{page.title}</DialogTitle><div className="mt-3 min-h-0 flex-1"><DocumentFrame page={page} expanded onClose={() => setExpanded(false)} /></div></DialogPopup></Dialog>}
    </section>
  );
}
