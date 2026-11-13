// Writes src/content/docs/reference/cli.md from `anastroctl --help`, walking every subcommand.
// The binary is $ANASTROCTL, else ../../target/debug/anastroctl (build it with `cargo build -p anastroctl`).
// Run with `pnpm gen:cli` in sites/docs.
import { execFileSync } from "node:child_process";
import { writeFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const site = resolve(here, "..");
const bin = process.env.ANASTROCTL || resolve(site, "../../target/debug/anastroctl");
const out = resolve(site, "src/content/docs/reference/cli.md");

function help(path) {
  return execFileSync(bin, [...path, "--help"], {
    encoding: "utf8",
    env: { PATH: process.env.PATH, HOME: process.env.HOME, NO_COLOR: "1", TERM: "dumb", COLUMNS: "10000" },
  });
}

// Spec references: "(§5.5)", "(§19.4–§19.7)", "(§9.6, §13.7)", and bare "§8.2".
function stripSpec(s) {
  return s
    .replace(/\s*\((?:\s*§[\d.]+(?:\s*[–-]\s*§?[\d.]+)?\s*,?)+\)/g, "")
    .replace(/\s*§[\d.]*\d(?:\s*[–-]\s*§?[\d.]*\d)?/g, "")
    .replace(/\s+([,.;:])/g, "$1")
    .trim();
}

// Parse clap's help output into description, usage and sections of entries.
function parse(text) {
  const lines = text.replace(/\r/g, "").split("\n");
  let i = 0;
  const desc = [];
  while (i < lines.length && !lines[i].startsWith("Usage:")) desc.push(lines[i++]);
  const usage = [];
  if (i < lines.length) {
    usage.push(lines[i++].slice("Usage:".length).trim());
    while (i < lines.length && /^\s+\S/.test(lines[i])) usage.push(lines[i++].trim());
  }
  const sections = {};
  const extra = [];
  let cur = null;
  for (; i < lines.length; i++) {
    const line = lines[i];
    const head = line.match(/^([A-Z][A-Za-z ]*):$/);
    if (head) {
      cur = sections[head[1]] = [];
      continue;
    }
    if (!line.trim()) continue;
    const indent = line.match(/^ */)[0].length;
    if (cur && indent >= 2 && indent <= 6) {
      const m = line.match(/^\s+(\S.*?)(?:\s{2,}(.*))?$/);
      cur.push({ name: m[1], text: (m[2] || "").trim() });
    } else if (cur && indent > 6 && cur.length) {
      const last = cur[cur.length - 1];
      last.text = (last.text ? last.text + " " : "") + line.trim();
    } else {
      cur = null;
      extra.push(line.trim());
    }
  }
  return {
    desc: desc.join("\n").trim().split(/\n\s*\n/).map((p) => p.replace(/\s*\n\s*/g, " ")).filter(Boolean),
    usage,
    sections,
    extra,
  };
}

// Pull clap's trailing "[default: x]", "[env: X=]", "[possible values: …]", "[alias: …]" out of a description.
function meta(text) {
  const found = {};
  const rest = text
    .replace(/\[(default|env|possible values|aliases|alias): ([^\]]*)\]/g, (_, k, v) => {
      found[k === "aliases" ? "alias" : k] = v.trim();
      return "";
    })
    .trim();
  return { text: stripSpec(rest), ...found };
}

function longFlag(name) {
  const m = name.match(/--[\w-]+/);
  return m ? m[0] : name;
}

const code = (s) => "`" + s + "`";
const list = (v) => v.split(/,\s*/).map(code).join(", ");

// Markdown-safe table cell: keep code spans, escape HTML-like text and pipes outside them.
function prose(s) {
  return s
    .split(/(`[^`]*`)/)
    .map((part, n) => (n % 2 ? part : part.replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/([*_])/g, "\\$1")))
    .join("");
}
const cell = (s) => prose(s).replace(/\|/g, "\\|");

function describe(entry) {
  const m = meta(entry.text);
  const parts = [];
  if (m.text) parts.push(m.text.replace(/([^.!?])$/, "$1."));
  if (m["possible values"]) parts.push(`One of ${list(m["possible values"])}.`);
  if (m.default !== undefined) parts.push(`Default: ${code(m.default)}.`);
  if (m.env) parts.push(`Env: ${code(m.env.replace(/=$/, ""))}.`);
  return cell(parts.join(" "));
}

function table(header, entries) {
  const rows = entries.map((e) => `| ${code(e.name.replace(/\|/g, "\\|"))} | ${describe(e)} |`);
  return [`| ${header} | Description |`, "| --- | --- |", ...rows].join("\n");
}

const slug = (path) => ["anastroctl", ...path].join("-").toLowerCase();

const root = parse(help([]));
const globalOptions = [...(root.sections.Options || []), ...(root.sections["Global options"] || [])];
const globals = new Set(globalOptions.map((e) => longFlag(e.name)));
const body = [];

function walk(path, alias) {
  const h = path.length ? parse(help(path)) : root;
  const subs = (h.sections.Commands || []).filter((e) => e.name !== "help");
  if (path.length) {
    body.push(`## anastroctl ${path.join(" ")}`, "");
    for (const p of h.desc) body.push(prose(stripSpec(meta(p).text).replace(/([^.!?:])$/, "$1.")), "");
    if (alias) body.push(`Alias: ${list(alias)}.`, "");
    body.push("```sh", ...h.usage, "```", "");
    if (subs.length) body.push(table("Command", subs.map((e) => ({ ...e, name: e.name }))).replace(
      /^\| `([^`]+)` \|/gm,
      (all, n) => (n === "Command" ? all : `| [${code(n)}](#${slug([...path, n])}) |`),
    ), "");
    const args = h.sections.Arguments || [];
    if (args.length) body.push(table("Argument", args), "");
    const opts = (h.sections.Options || []).filter((e) => !globals.has(longFlag(e.name)));
    if (opts.length) body.push(table("Option", opts), "");
    if (path.length === 1 && h.sections["Operator options"]?.length) {
      body.push("Operator options, accepted before or after the subcommand:", "",
        table("Option", h.sections["Operator options"]), "");
    }
    for (const p of h.extra) body.push(prose(stripSpec(p)), "");
  }
  for (const e of subs) walk([...path, e.name], meta(e.text).alias);
}

walk([]);

const top = (root.sections.Commands || []).filter((e) => e.name !== "help");
const commandsTable = table("Command", top).replace(
  /^\| `([^`]+)` \|/gm,
  (all, n) => (n === "Command" ? all : `| [${code(n)}](#${slug([n])}) |`),
);

const page = [
  "---",
  "# Generated by scripts/gen-cli.mjs from `anastroctl --help`. Don't edit: run `pnpm gen:cli` in sites/docs.",
  "title: anastroctl",
  "description: Every anastroctl command, its arguments and options, generated from the CLI's own help.",
  "sidebar:",
  "  order: 1",
  "---",
  "",
  "This page is generated from `anastroctl --help`. To regenerate it after changing the CLI, run `cargo build -p anastroctl`, then `pnpm gen:cli` in `sites/docs` (set `ANASTROCTL` to use another binary).",
  "",
  ...root.desc.map((p) => prose(stripSpec(p).replace(/([^.!?])$/, "$1."))),
  "",
  "```sh",
  ...root.usage,
  "```",
  "",
  "## Global options",
  "",
  "These work with every command. Each command's own options are listed under it.",
  "",
  table("Option", globalOptions),
  "",
  "## Commands",
  "",
  commandsTable,
  "",
  ...body,
];

writeFileSync(out, page.join("\n").replace(/\n{3,}/g, "\n\n").trimEnd() + "\n");
console.log(`wrote ${out}`);
