// T3 Code's EffortGlyph (MIT; see THIRD_PARTY_NOTICES.md): effort as rising
// bars, for Settings → Appearance's effort display.
import type { Effort } from "@/lib/traits";

const HEIGHT = 14;
// Bars stop this far above the box's bottom, which puts their flat base on the text baseline.
const BASELINE_INSET = 2;
const MAX_BARS = 7;

/** One bar per level, filled up to `current`, an `off` level as none filled; none for too few or too many levels. */
export function effortGlyph(efforts: readonly Effort[], current: Effort | null): { count: number; filled: number } | null {
  if (efforts.length < 2 || efforts.length > MAX_BARS || current === null) return null;
  const startsAtOff = efforts[0] === "off";
  const index = efforts.indexOf(current);
  if (index < 0) return null;
  return { count: startsAtOff ? efforts.length - 1 : efforts.length, filled: startsAtOff ? index : index + 1 };
}

/** Bar heights that rise by one whole-pixel step, from about half height up to `maxBar`. */
function heights(count: number, maxBar: number): number[] {
  const step = Math.max(1, Math.round(maxBar / 2 / Math.max(count - 1, 1)));
  return Array.from({ length: count }, (_, i) => maxBar - (count - 1 - i) * step);
}

export function EffortGlyph({ count, filled }: { count: number; filled: number }) {
  const width = 4 * count - 2;
  const maxBar = HEIGHT - BASELINE_INSET;
  return (
    <svg aria-hidden="true" width={width} height={HEIGHT} viewBox={`0 0 ${width} ${HEIGHT}`} style={{ width, height: HEIGHT }} className="shrink-0 text-current">
      {heights(count, maxBar).map((h, i) => (
        <rect key={i} x={i * 4} y={maxBar - h} width={2} height={h} fill="currentColor" opacity={i < filled ? 1 : 0.4} />
      ))}
    </svg>
  );
}
