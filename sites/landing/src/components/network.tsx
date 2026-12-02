// The hero: an agent's hypha (left) and a machine's (right) join across the gap for the
// work, then let go. Three lanes, each on its own beat (styles.css, .net).

const lanes = [
  {
    agent: "M-10 52 C120 62 220 42 330 72 C400 90 450 82 520 86",
    machine: "M1110 62 C980 74 880 52 770 78 C700 94 640 84 580 86",
    bridge: "M520 86 C540 90 560 82 580 86",
  },
  {
    agent: "M-10 132 C110 122 200 152 310 142 C390 134 450 128 515 132",
    machine: "M1110 142 C990 130 900 156 790 144 C710 136 650 130 585 132",
    bridge: "M515 132 C540 128 560 136 585 132",
  },
  {
    agent: "M-10 206 C130 201 230 221 340 201 C410 189 460 197 505 197",
    machine: "M1110 211 C970 205 880 223 760 203 C690 191 640 197 595 197",
    bridge: "M505 197 C540 201 560 193 595 197",
  },
];

const branches = [
  { d: "M330 72 C350 42 380 22 430 8", kind: "agent" },
  { d: "M310 142 C330 167 350 192 395 234", kind: "agent" },
  { d: "M770 78 C750 48 720 28 680 10", kind: "machine" },
  { d: "M790 144 C810 172 840 202 880 238", kind: "machine" },
] as const;

export function Network() {
  return (
    <figure className="m-0 flex min-h-0 flex-1 flex-col">
      <svg
        className="net block min-h-0 w-full flex-1"
        viewBox="0 0 1100 240"
        preserveAspectRatio="xMidYMid slice"
        fill="none"
        strokeLinecap="round"
        role="img"
        aria-label="Hyphae from agents on the left and machines on the right join across the gap, then let go."
      >
        {branches.map((b) => (
          <path
            key={b.d}
            d={b.d}
            className="grow"
            stroke={b.kind === "agent" ? "var(--an-agent)" : "var(--an-machine)"}
            strokeWidth={1.3}
            strokeOpacity={0.35}
            pathLength={1}
            style={{ "--len": 1 } as React.CSSProperties}
          />
        ))}
        {lanes.map((lane, i) => (
          <g key={i} className={`lane lane-${i + 1}`}>
            <path className="strand" d={lane.agent} stroke="var(--an-agent)" strokeWidth={2} />
            <path className="strand" d={lane.machine} stroke="var(--an-machine)" strokeWidth={2} />
            <path className="bridge" d={lane.bridge} stroke="var(--an-ink)" strokeWidth={3.4} />
          </g>
        ))}
      </svg>
    </figure>
  );
}

export function NetworkKey() {
  return (
    <div className="mx-auto flex max-w-6xl flex-wrap items-center gap-x-6 gap-y-2 px-5 py-3 font-mono text-xs text-muted sm:px-8">
      <Key color="var(--an-agent)">Threads</Key>
      <Key color="var(--an-machine)">MicroVMs</Key>
      <Key color="var(--an-ink)" thick>
        Attached for the run
      </Key>
      <span className="sm:ml-auto">Open source (AGPL-3.0) · Signed ISOs for x86_64 &amp; aarch64</span>
    </div>
  );
}

function Key({ color, thick, children }: { color: string; thick?: boolean; children: React.ReactNode }) {
  return (
    <span className="inline-flex items-center gap-2">
      <span
        aria-hidden
        className="inline-block w-5 rounded-full"
        style={{ background: color, height: thick ? 4 : 2.5 }}
      />
      {children}
    </span>
  );
}
