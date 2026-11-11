// T3 Code's MathTypeset (MIT; see THIRD_PARTY_NOTICES.md): KaTeX lives in this
// chunk, loaded once a formula shows.
import katex from "katex";
import "katex/dist/katex.min.css";

const cache = new Map<string, string>();

/** A formula as KaTeX's HTML, or "" when it can't parse it (mid-stream, say). */
export function typeset(tex: string, display: boolean): string {
  const key = `${display ? "display" : "inline"}:${tex}`;
  let html = cache.get(key);
  if (html !== undefined) return html;
  try {
    // No \href, \url or other commands that emit active HTML.
    html = katex.renderToString(tex, { displayMode: display, output: "htmlAndMathml", throwOnError: true, trust: false, strict: "ignore", maxSize: 20, maxExpand: 1000 });
  } catch {
    html = "";
  }
  if (cache.size > 1000) cache.clear();
  cache.set(key, html);
  return html;
}
