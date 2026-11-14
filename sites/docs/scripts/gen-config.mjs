// Writes src/content/docs/reference/configuration.md from schema/anastro.config.schema.json
// (generated from crates/config by `just codegen`). Run with `pnpm gen:config` in sites/docs.
import { readFileSync, writeFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const site = resolve(here, "..");
const schemaPath = resolve(site, "../../schema/anastro.config.schema.json");
const out = resolve(site, "src/content/docs/reference/configuration.md");
const schema = JSON.parse(readFileSync(schemaPath, "utf8"));
const defs = schema.$defs || {};

const deref = (s) => {
  while (s && s.$ref) s = { ...defs[s.$ref.replace("#/$defs/", "")], ...strip$ref(s) };
  return s || {};
};
const strip$ref = ({ $ref, ...rest }) => rest;

// Drop `null` from a type: every nullable key here is simply optional.
function unnull(s) {
  s = deref(s);
  if (s.anyOf) {
    const rest = s.anyOf.filter((x) => x.type !== "null");
    if (rest.length === 1) {
      const { anyOf, ...own } = s;
      return { ...deref(rest[0]), ...own, nullable: true };
    }
  }
  if (Array.isArray(s.type) && s.type.includes("null")) {
    const t = s.type.filter((x) => x !== "null");
    return { ...s, type: t.length === 1 ? t[0] : t, nullable: true };
  }
  return s;
}

const isTable = (s) => s.type === "object" && s.properties;
const isRefTo = (raw, name) => {
  const r = raw.$ref || (raw.anyOf || []).map((x) => x.$ref).find(Boolean);
  return r === `#/$defs/${name}`;
};

// Spec references: "(§4.4)", "(§18.2, §18.9)", and bare "§8.2".
function stripSpec(s) {
  return s
    .replace(/\s*\((?:\s*§[\d.]+(?:\s*[–-]\s*§?[\d.]+)?\s*,?)+\)/g, "")
    .replace(/\s*§[\d.]*\d(?:\s*[–-]\s*§?[\d.]*\d)?/g, "")
    .replace(/\s+([,.;:])/g, "$1")
    .trim();
}

function prose(s) {
  return s
    .split(/(`[^`]*`)/)
    .map((part, n) => (n % 2 ? part : part.replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/([*_])/g, "\\$1")))
    .join("");
}
const cell = (s) => prose(s).replace(/\|/g, "\\|");
const text = (d) => (d ? stripSpec(d.replace(/\s*\n\s*/g, " ")) : "");
const code = (s) => "`" + String(s).replace(/\|/g, "\\|") + "`";

function toml(v) {
  if (v === null || v === undefined) return undefined;
  if (typeof v === "string") return JSON.stringify(v);
  if (Array.isArray(v)) return "[" + v.map(toml).join(", ") + "]";
  if (typeof v === "object")
    return Object.keys(v).length ? "{ " + Object.entries(v).map(([k, x]) => `${k} = ${toml(x)}`).join(", ") + " }" : "{}";
  return String(v);
}

function typeName(raw) {
  if (isRefTo(raw, "SecretRef")) return "secret reference";
  const s = unnull(raw);
  if (s.enum || s.oneOf) return "string";
  if (s.type === "array") return `array of ${typeName(s.items || {})}`;
  if (s.type === "object") {
    if (s.properties) return "table";
    const ap = s.additionalProperties;
    return ap && typeof ap === "object" ? `table of ${typeName(ap)}` : "table";
  }
  if (s.type === "number") return "number";
  return s.type || "any";
}

function allowed(raw) {
  let s = unnull(raw);
  if (s.type === "array") s = unnull(s.items || {});
  if (s.enum) return { list: s.enum.map((v) => code(toml(v))).join(", ") };
  if (s.oneOf && s.oneOf.every((x) => "const" in x))
    return {
      list: s.oneOf.map((x) => code(toml(x.const))).join(", "),
      notes: s.oneOf.filter((x) => x.description).map((x) => `${code(toml(x.const))}: ${text(x.description)}`),
    };
  return null;
}

// One section per table: its own keys in a table, then its sub-tables.
const sections = [];

// Keys the config accepts but nothing reads yet (checked by hand against the crates;
// keep in step when one starts being used). A table's name covers every key in it.
const NOT_USED = new Set([
  "cloudflare",
  "network.wireguard",
  "postgres.upgrade.max_write_pause",
  "postgres.upgrade.auto_cutover",
  "filesystem.peers",
  "pidurable.dsn",
  "pidurable.inline_payload_max",
  "pidurable.payload_store",
  "pidurable.compacted_event_retention",
  "inference.policy.on_limit",
  "inference.policy.default_daily_budget",
  "secrets.unseal",
  "upgrade.image",
  "upgrade.channel",
  "upgrade.auto",
  "upgrade.window",
  "node.storage.postgres_disk",
  "node.worker.warm_pools",
]);
// Context not carried by the schema. Keep these notes here so regeneration preserves them.
const descriptions = {
  "node.boot.secure_boot": "Require Secure Boot for node health. Set false only for an explicit local development node.",
  "machines.destroy_after_archive": "Destroy eligible machines created by archived threads after this interval. Retained machines, attachments, pins and recovery guards block expiry.",
  "pidurable.rolled_back_retention": "Collect abandoned rollback branches after this interval, preserving ancestors used by surviving forks. Default: 30d.",
};
const sectionNotes = {
  upgrade: "Release download limits are active. Image, channel and automatic-upgrade settings are not used yet.",
  "upgrade.download": "All byte and time limits must be finite. Validation rejects values above the hard caps below. Redirects stay on the release URL's scheme, host and port; max_redirects = 0 disables them. Downloads ignore ambient proxies and compressed content encodings.",
};
const downloadCaps = {
  max_artifact_bytes: "64 GiB", max_release_bytes: "128 GiB", max_manifest_bytes: "8 MiB",
  min_free_bytes: "1 TiB", connect_timeout: "60s", first_byte_timeout: "2m", idle_timeout: "5m",
  total_timeout: "4h", max_redirects: "5", max_concurrent: "4", max_headers: "128", max_header_bytes: "65536",
};
const notUsed = (path) => path.split(".").some((_, i, a) => NOT_USED.has(a.slice(0, i + 1).join(".")));

function table(path, raw, inherited, intro, array = false, skipOwn = false) {
  const s = unnull(raw);
  const required = new Set(s.required || []);
  const rows = [];
  const subs = [];
  for (const [key, praw] of Object.entries(s.properties || {})) {
    const p = unnull(praw);
    const def = praw.default !== undefined ? praw.default : inherited && inherited[key];
    const desc = text(praw.description) || descriptions[`${path}.${key}`] || "";
    if (isTable(p) && !isRefTo(praw, "SecretRef")) {
      subs.push(() => table(`${path}.${key}`, praw, def, desc));
    } else if (p.type === "object" && p.additionalProperties && isTable(unnull(p.additionalProperties))) {
      subs.push(() => table(`${path}.${key}.<name>`, p.additionalProperties, undefined, desc));
    } else if (p.type === "array" && p.items && isTable(unnull(p.items))) {
      subs.push(() => table(`${path}.${key}`, p.items, undefined, desc, true));
    } else {
      rows.push({ key, praw, def, desc, required: required.has(key), inert: notUsed(`${path}.${key}`) && !notUsed(path) });
    }
  }
  const own = skipOwn ? "" : text(s.description);
  const descs = [...new Set([intro, own].filter((d) => d && !/^`\[[^\]]+\]`\.?$/.test(d)))];
  if (rows.length || descs.length) sections.push({ path, array, descs, rows, inert: notUsed(path) });
  for (const f of subs) f();
}

function renderRow(r) {
  const parts = [];
  if (r.desc) parts.push(r.desc.replace(/([^.!?])$/, "$1."));
  const a = allowed(r.praw);
  if (a) {
    parts.push(`${typeName(r.praw).startsWith("array") ? "Each one of" : "One of"} ${a.list}.`);
    if (a.notes) parts.push(...a.notes.map((n) => n.replace(/([^.!?])$/, "$1.")));
  }
  if (r.inert) parts.push("Not used yet.");
  const d = toml(r.def);
  const dflt = d !== undefined ? code(d) : r.required ? "required" : "";
  return `| ${code(r.key)} | ${typeName(r.praw)} | ${dflt} | ${cell(parts.join(" "))} |`;
}

function render(sec) {
  const name = sec.array ? `[[${sec.path}]]` : `[${sec.path}]`;
  const lines = [`## ${name.replace(/</g, "&lt;").replace(/>/g, "&gt;")}`, ""];
  for (const d of sec.descs) lines.push(prose(d.replace(/([^.!?])$/, "$1.")), "");
  if (sec.inert) lines.push("Accepted, but nothing reads this table yet.", "");
  if (sectionNotes[sec.path]) lines.push(sectionNotes[sec.path], "");
  if (sec.rows.length) {
    lines.push("| Key | Type | Default | Description |", "| --- | --- | --- | --- |");
    lines.push(...sec.rows.map((r) => {
      const row = renderRow(r);
      const cap = sec.path === "upgrade.download" && downloadCaps[r.key];
      return cap ? row.replace(/ \|$/, ` Hard cap: ${cap}. |`) : row;
    }), "");
  }
  return lines;
}

const clusterSections = [];
const nodeSections = [];
for (const [key, raw] of Object.entries(schema.properties)) {
  const before = sections.length;
  const p = unnull(raw);
  if (p.type === "object" && !p.properties && p.additionalProperties && isTable(unnull(p.additionalProperties))) {
    table(`${key}.<name>`, p.additionalProperties, undefined, text(raw.description));
  } else {
    table(key, raw, raw.default, key === "node" ? "" : text(raw.description), false, key === "node");
  }
  (key === "node" ? nodeSections : clusterSections).push(...sections.slice(before));
}

const page = [
  "---",
  "# Generated by scripts/gen-config.mjs from schema/anastro.config.schema.json. Don't edit: run `pnpm gen:config` in sites/docs.",
  "title: Configuration",
  "description: Every table and key in anastro.toml and nodes/<name>.toml, with its type, default and allowed values.",
  "sidebar:",
  "  order: 2",
  "---",
  "",
  "This page is generated from the config's JSON Schema, `schema/anastro.config.schema.json`. To regenerate it after changing a config type, run `just codegen`, then `pnpm gen:config` in `sites/docs`.",
  "",
  "A cluster's config repo holds one `anastro.toml` for the whole cluster and one `nodes/<name>.toml` per node. Each node runs the two merged, the node file winning on conflicts. To check the repo and see what a node gets:",
  "",
  "```sh",
  "anastroctl cluster validate",
  "anastroctl cluster config render -n <node>",
  "```",
  "",
  "Keys that hold credentials take a secret reference, `\"secret:<path>\"`, never the value: values go in the encrypted secrets bundle, `secrets.age`, with `anastroctl cluster bundle set <path>`. Keys with neither a default nor \"required\" are optional. Unknown keys are rejected.",
  "",
  "## anastro.toml",
  "",
  "The cluster file. Only `[cluster]` is required.",
  "",
  ...clusterSections.flatMap(render),
  "## nodes/&lt;name&gt;.toml",
  "",
  "Each node's own file, under `[node]`. A node with the `controlplane` role must be listed in `cluster.control_plane`.",
  "",
  ...nodeSections.flatMap(render),
];

writeFileSync(out, page.join("\n").replace(/\n{3,}/g, "\n\n").trimEnd() + "\n");
console.log(`wrote ${out}`);
