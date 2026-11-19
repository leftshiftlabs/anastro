const units: [Intl.RelativeTimeFormatUnit, number][] = [
  ["day", 86_400],
  ["hour", 3_600],
  ["minute", 60],
  ["second", 1],
];

const rtf = new Intl.RelativeTimeFormat("en", { numeric: "auto", style: "narrow" });

/** `3 min. ago`, from an RFC 3339 time or epoch milliseconds. */
export function ago(t: string | number | null | undefined, now = Date.now()): string {
  if (t === null || t === undefined) return "—";
  const secs = Math.round((new Date(t).getTime() - now) / 1000);
  for (const [unit, size] of units) {
    if (Math.abs(secs) >= size || unit === "second") return rtf.format(Math.trunc(secs / size), unit);
  }
  return "";
}

/** `2h 05m`, how long since `since`. */
export function duration(since: string | null | undefined, now = Date.now()): string {
  if (!since) return "—";
  const mins = Math.max(0, Math.floor((now - new Date(since).getTime()) / 60_000));
  if (mins < 60) return `${mins}m`;
  const hours = Math.floor(mins / 60);
  if (hours < 48) return `${hours}h ${String(mins % 60).padStart(2, "0")}m`;
  return `${Math.floor(hours / 24)}d ${hours % 24}h`;
}

/** `850ms`, `4.2s`, `12s`, `1h 2m 5s`: how long something took (T3 Code's formatDuration). */
export function formatDuration(ms: number): string {
  if (!Number.isFinite(ms) || ms < 0) return "0ms";
  if (ms < 1_000) return `${Math.max(1, Math.round(ms))}ms`;
  if (ms < 10_000) {
    const tenths = Math.round(ms / 100) / 10;
    return tenths >= 10 ? "10s" : `${tenths.toFixed(1)}s`;
  }
  if (ms < 60_000) return `${Math.round(ms / 1_000)}s`;
  const total = Math.round(ms / 1_000);
  const hours = Math.floor(total / 3_600);
  const minutes = Math.floor((total % 3_600) / 60);
  const seconds = total % 60;
  return [hours && `${hours}h`, minutes && `${minutes}m`, seconds && `${seconds}s`].filter(Boolean).join(" ");
}

export function bytes(n: number): string {
  const gib = n / 2 ** 30;
  return gib >= 1 ? `${+gib.toFixed(1)} GiB` : `${Math.round(n / 2 ** 20)} MiB`;
}

/** A file's size as a person reads it: `512 B`, `1.2 KB`, `3.4 MB` (T3 Code's formatBytes). */
export function fileSize(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${+(n / 1024).toFixed(1)} KB`;
  return `${+(n / 1024 / 1024).toFixed(1)} MB`;
}

/** What a node or build runs: `Release 27 · efb90e2c`, either part alone, or `Unknown`. */
export function release(image: string | null | undefined, sha: string | null | undefined): string {
  const parts = [image && `Release ${image}`, sha?.slice(0, 8)].filter(Boolean);
  return parts.length ? parts.join(" · ") : "Unknown";
}

/** The first characters of an ID or snapshot, as people quote them. */
export function short(id: string | null | undefined, n = 8): string {
  return id ? id.slice(0, n) : "—";
}

/** How chat times read (T3 Code's timestampFormat): your locale's clock, or a 12 or 24 hour one. */
export type TimestampFormat = "locale" | "12-hour" | "24-hour";

const clockFor = (format: TimestampFormat) =>
  new Intl.DateTimeFormat(undefined, {
    hour: format === "24-hour" ? "2-digit" : "numeric",
    minute: "2-digit",
    ...(format === "12-hour" ? { hour12: true } : format === "24-hour" ? { hourCycle: "h23" as const } : {}),
  });

let clock = clockFor("locale");

/** Use this clock for the times stamps show from now on (the Interface setting). */
export function setClock(format: TimestampFormat) {
  clock = clockFor(format);
}
const monthDay = new Intl.DateTimeFormat(undefined, { month: "numeric", day: "numeric" });
const monthDayYear = new Intl.DateTimeFormat(undefined, { month: "numeric", day: "numeric", year: "numeric" });
// English, like the ordinal: a localized month would read "4th Juni 2026".
const monthName = new Intl.DateTimeFormat("en-US", { month: "long" });

/** When a chat row happened, as T3 Code labels it: `9:05 AM`, `yesterday at 9:05 AM`, `11/3 9:05 AM`. */
export function stamp(t: number, now = Date.now()): string {
  const date = new Date(t);
  const today = new Date(now);
  const time = clock.format(date);
  // Round so DST's 23 and 25 hour days still count as whole days.
  const days = Math.round(
    (new Date(today.getFullYear(), today.getMonth(), today.getDate()).getTime() -
      new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime()) /
      86_400_000,
  );
  if (days <= 0) return time;
  if (days === 1) return `yesterday at ${time}`;
  return `${(date.getFullYear() === today.getFullYear() ? monthDay : monthDayYear).format(date)} ${time}`;
}

/** A time to come, as T3 Code's formatUpcomingTimestamp: `9:05 AM`, `tomorrow at 9:05 AM`, `11/3 9:05 AM`. */
export function upcoming(t: number, now = Date.now()): string {
  const date = new Date(t);
  const today = new Date(now);
  const time = clock.format(date);
  const days = Math.round(
    (new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime() -
      new Date(today.getFullYear(), today.getMonth(), today.getDate()).getTime()) /
      86_400_000,
  );
  if (days <= 0) return time;
  if (days === 1) return `tomorrow at ${time}`;
  return `${(date.getFullYear() === today.getFullYear() ? monthDay : monthDayYear).format(date)} ${time}`;
}

/** A stamp's tooltip: `9:05 AM, 3rd November 2026`. */
export function fullStamp(t: number): string {
  const date = new Date(t);
  const day = date.getDate();
  const suffix = day % 100 >= 11 && day % 100 <= 13 ? "th" : (["th", "st", "nd", "rd"][day % 10] ?? "th");
  return `${clock.format(date)}, ${day}${suffix} ${monthName.format(date)} ${date.getFullYear()}`;
}

/** `My Project` → `my-project`: a name as the API takes it (lowercase letters, digits and inner dashes, at most 40). */
export function slug(name: string): string {
  return name
    .normalize("NFKD")
    .replace(/[\u0300-\u036f]/g, "")
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+/, "")
    .slice(0, 40)
    .replace(/-+$/, "");
}
