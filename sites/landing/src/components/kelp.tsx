import { latestVersion } from "../links";

const stops = [
  { at: "0%", hex: "#08130F", light: false },
  { at: "25%", hex: "#15332F", light: false },
  { at: "50%", hex: "#51664D", light: false },
  { at: "75%", hex: "#A5A36E", light: true },
  { at: "100%", hex: "#E3D7A4", light: true },
];

export function SectionMark({ n, of = 6, tag }: { n: number; of?: number; tag?: string }) {
  const pad = (v: number) => String(v).padStart(2, "0");
  return (
    <div className="mb-4 flex items-center gap-3">
      <span className="font-mono text-[0.95rem] tracking-tight" aria-hidden>
        <span className="font-semibold text-ink">{pad(n)}</span>
        <span className="text-muted">/{pad(of)}</span>
      </span>
      {tag && <span className="pill">{tag}</span>}
    </div>
  );
}

export function Spec({ rows }: { rows: [string, string][] }) {
  return (
    <dl className="m-0 grid gap-1 font-mono text-[0.78rem]">
      {rows.map(([k, v]) => (
        <div key={k} className="flex items-baseline justify-between gap-4">
          <dt className="opacity-75">{k}</dt>
          <dd className="m-0 text-right">{v}</dd>
        </div>
      ))}
    </dl>
  );
}

// The hero's specimen card: the kelp gradient behind fluted glass, named sideways.
export function KelpCard() {
  return (
    <figure className="relative m-0 flex min-h-[20rem] lg:min-h-[24rem] flex-col overflow-hidden border border-rule">
      <div className="kelp fluted fluted-card absolute inset-0" aria-hidden />
      <div className="relative flex items-center justify-between gap-3 px-4 pt-4">
        <span className="font-mono text-[0.95rem]">
          <span className="font-semibold">v{latestVersion}</span>
          <span className="text-ink/70">/signed</span>
        </span>
        <span className="pill">appliance OS</span>
      </div>
      <div className="relative flex flex-1 items-start px-4 pt-6">
        <span
          className="display text-[3.75rem] leading-none text-white sm:text-[4.5rem]"
          style={{ writingMode: "vertical-rl", transform: "rotate(180deg)" }}
        >
          Anastro
        </span>
      </div>
      <figcaption className="relative px-4 pt-3 pb-4 text-kelp-0">
        <p className="m-0 mb-2 font-mono text-[0.78rem]">--os-anastro</p>
        <Spec
          rows={[
            ["arch", "x86_64 · aarch64"],
            ["isolation", "microVM"],
            ["license", "AGPL-3.0"],
          ]}
        />
      </figcaption>
    </figure>
  );
}

export function Swatches() {
  return (
    <div className="grid grid-cols-5" aria-label="Kelp forest palette">
      {stops.map((s) => (
        <div
          key={s.hex}
          className={`h-16 px-1.5 pt-2.5 sm:px-3 font-mono text-[0.7rem] leading-snug sm:h-20 ${
            s.light ? "text-kelp-0/85" : "text-ink/90"
          }`}
          style={{ background: s.hex }}
        >
          {s.at}
          <br />
          {s.hex}
        </div>
      ))}
    </div>
  );
}

// The brand mark in the landing's colors: kelp and sea-teal legs, a sand crossbar.
export function Mark({ size }: { size: number }) {
  return (
    <svg viewBox="0 0 48 48" width={size} height={size} fill="none" strokeLinecap="round" aria-hidden>
      <path d="M11 42C13.5 30 17 17 21.5 7" stroke="var(--an-agent)" strokeWidth="4.6" />
      <path d="M37 42C34.5 30 31 17 26.5 7" stroke="var(--an-machine)" strokeWidth="4.6" />
      <path d="M15.6 28C20 25 28 25 32.4 28" stroke="var(--an-ink)" strokeWidth="5.2" />
    </svg>
  );
}
