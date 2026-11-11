// What the chat's markdown does beyond GFM (T3 Code's markdown pipeline, MIT; see
// THIRD_PARTY_NOTICES.md): `<details>` blocks, and tables copied as Markdown or CSV.

type Node = { type: string; value?: string; children?: Node[]; data?: Record<string, unknown> };

const OPEN = /^<details(\s[^>]*)?>/i;
const CLOSE = /<\/details\s*>\s*$/i;

function summaryOf(html: string): string {
  const m = /<summary(?:\s[^>]*)?>([\s\S]*?)<\/summary\s*>/i.exec(html);
  return (m?.[1] ?? "").replace(/<[^>]*>/g, "").trim();
}

function wrap(children: Node[]): Node[] {
  const out: Node[] = [];
  for (let i = 0; i < children.length; i++) {
    const node = children[i];
    const html = node.type === "html" ? (node.value ?? "").trim() : "";
    if (!OPEN.test(html)) {
      if (node.children) node.children = wrap(node.children);
      out.push(node);
      continue;
    }
    // Its body runs to the `</details>` that closes it (one in its own HTML doesn't count), or to the end while it streams.
    let depth = 1;
    let j = i + 1;
    if (CLOSE.test(html)) depth = 0;
    for (; depth > 0 && j < children.length; j++) {
      const v = children[j].type === "html" ? (children[j].value ?? "") : "";
      depth += (v.match(/<details[\s>]/gi) ?? []).length - (v.match(/<\/details\s*>/gi) ?? []).length;
      if (depth <= 0) break;
    }
    const body = wrap(children.slice(i + 1, j));
    const summary = summaryOf(html);
    out.push({
      type: "details",
      data: { hName: "details", hProperties: /\sopen(?:\s|=|>|$)/i.test(html.slice(0, html.indexOf(">") + 1)) ? { open: true } : {} },
      children: [{ type: "detailsSummary", data: { hName: "summary" }, children: [{ type: "text", value: summary || "Details" }] }, ...body],
    });
    i = j;
  }
  return out;
}

/** `<details><summary>…</summary>` … `</details>` in markdown as a details block, its body still markdown (T3 Code's MarkdownDetails). */
export function remarkDetails() {
  return (tree: Node) => {
    if (tree.children) tree.children = wrap(tree.children);
  };
}

function cells(table: HTMLTableElement): string[][] {
  return [...table.rows].map((r) => [...r.cells].map((c) => (c.textContent ?? "").replace(/\s+/g, " ").trim()));
}

/** A rendered table back to Markdown (T3 Code's serializeTableElementToMarkdown). */
export function tableToMarkdown(table: HTMLTableElement): string {
  const [head = [], ...body] = cells(table).map((r) => r.map((c) => c.replace(/\|/g, "\\|")));
  const line = (r: string[]) => `| ${r.join(" | ")} |`;
  return [line(head), line(head.map(() => "---")), ...body.map(line)].join("\n");
}

/** A rendered table as CSV (T3 Code's serializeTableElementToCsv). */
export function tableToCsv(table: HTMLTableElement): string {
  return cells(table)
    .map((r) => r.map((c) => (/[",\n]/.test(c) ? `"${c.replace(/"/g, '""')}"` : c)).join(","))
    .join("\n");
}
