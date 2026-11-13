export type HtmlRender = { html: string; title: string; height: number };

/** Only our publishing tool's successful, bounded result becomes an executable frame. */
export function htmlRenderOf(call: { name: string; result?: { isError: boolean; details?: unknown } }): HtmlRender | undefined {
  if (call.name !== "html_render" || !call.result || call.result.isError) return;
  const details = call.result.details;
  if (!details || typeof details !== "object" || !("html_render" in details)) return;
  const value = details.html_render;
  if (!value || typeof value !== "object" || !("html" in value) || !("title" in value) || !("height" in value)) return;
  if (typeof value.html !== "string" || value.html.length > (8 << 20) || typeof value.title !== "string" || typeof value.height !== "number" || !Number.isFinite(value.height)) return;
  return { html: value.html, title: value.title, height: Math.max(80, Math.min(2000, value.height)) };
}

export const HTML_THEME_VARS = [
  "background", "foreground", "muted", "muted-foreground", "card", "card-foreground", "popover", "popover-foreground",
  "secondary", "secondary-foreground", "border", "input", "ring", "primary", "primary-foreground", "accent", "accent-foreground",
  "destructive", "destructive-foreground", "warning", "success", "info", "radius", "font-sans", "font-mono",
  "chart-1", "chart-2", "chart-3", "chart-4", "chart-5", "chart-6",
];

/** No same-origin permission: authored JavaScript cannot reach the host's DOM or cookies. */
export function htmlDocument(html: string): string {
  const csp = "default-src 'none'; script-src 'unsafe-inline' https:; style-src 'unsafe-inline' https:; img-src data: https:; font-src data: https:; connect-src 'none'; base-uri 'none'; form-action 'none'; frame-src 'none'; object-src 'none'";
  const bridge = `(() => {
    addEventListener('message', e => {
      if (e.source !== parent || e.data?.type !== 'anastro:theme') return;
      for (const [key, value] of Object.entries(e.data.variables ?? {})) {
        if (/^--[a-z0-9-]+$/.test(key) && typeof value === 'string') document.documentElement.style.setProperty(key, value);
      }
      document.documentElement.style.colorScheme = e.data.dark ? 'dark' : 'light';
    });
    let last = 0;
    const measure = () => {
      const height = Math.ceil(document.body?.getBoundingClientRect().height ?? 0);
      if (height !== last) { last = height; parent.postMessage({type:'anastro:height', height}, '*'); }
    };
    addEventListener('DOMContentLoaded', () => {
      new ResizeObserver(measure).observe(document.body);
      measure();
    });
    addEventListener('load', measure);
    addEventListener('keydown', e => {
      if (e.key === 'Escape' && !e.defaultPrevented) parent.postMessage({type:'anastro:escape'}, '*');
    });
  })();`;
  return `<!doctype html><html><head><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="${csp}"><style>:root{color:var(--foreground,#eee);font:14px var(--font-sans,system-ui,sans-serif)}html,body{margin:0;background:transparent}body{display:flow-root}*{box-sizing:border-box}</style><script>${bridge}</script></head><body>${html}</body></html>`;
}
