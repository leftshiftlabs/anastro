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

export function bytes(n: number): string {
  const gib = n / 2 ** 30;
  return gib >= 1 ? `${+gib.toFixed(1)} GiB` : `${Math.round(n / 2 ** 20)} MiB`;
}

/** The first characters of an ID or snapshot, as people quote them. */
export function short(id: string | null | undefined, n = 8): string {
  return id ? id.slice(0, n) : "—";
}
