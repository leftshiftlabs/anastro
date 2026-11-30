import { useState } from "react";

type Entry =
  | { kind: "you"; text: string }
  | { kind: "agent"; text: string }
  | { kind: "tool"; tool: string; command: string; result: string; snapshot: string };

const entries: Entry[] = [
  { kind: "you", text: "The auth test fails about one run in ten. Find out why." },
  {
    kind: "tool",
    tool: "machine_create",
    command: "auth-repro  github:acme/envs#node",
    result: "running on cp2",
    snapshot: "e01b",
  },
  {
    kind: "tool",
    tool: "bash",
    command: "pnpm test auth --repeat 50",
    result: "5 failed, 45 passed",
    snapshot: "7d90",
  },
  {
    kind: "agent",
    text: "Tokens are checked against a clock read before the request is sent, so a token issued in the same second can count as expired. I'll compare against the response time instead.",
  },
  {
    kind: "tool",
    tool: "bash",
    command: "git apply clock-skew.patch && pnpm test auth --repeat 50",
    result: "50 passed",
    snapshot: "c41e",
  },
  { kind: "agent", text: "Fixed: the test passed 50 runs in a row." },
];

function snapshotAt(index: number) {
  for (let i = index; i >= 0; i--) {
    const e = entries[i];
    if (e.kind === "tool") return e.snapshot;
  }
  return null;
}

export function ThreadDemo() {
  const [rolledTo, setRolledTo] = useState<number | null>(null);
  const last = entries.length - 1;
  const head = rolledTo ?? last;
  const kept = entries.slice(0, head + 1);
  const branch = rolledTo === null ? [] : entries.slice(head + 1);
  const snapshot = snapshotAt(head);

  return (
    <figure className="m-0">
      <div className="overflow-hidden rounded-xl border border-rule bg-panel shadow-[0_1px_0_var(--an-rule),0_24px_48px_-32px_rgb(23_35_58/0.45)]">
        <div className="flex flex-wrap items-center justify-between gap-3 border-b border-rule px-4 py-3">
          <span className="display text-[0.95rem]">Fix the flaky auth test</span>
          <span
            className="inline-flex items-center gap-2 rounded-full border border-rule px-2.5 py-0.5 font-mono text-xs text-muted"
            aria-live="polite"
          >
            <span className="size-1.5 rounded-full bg-agent" aria-hidden />
            auth-repro
            {snapshot ? <span className="text-ink">{snapshot}</span> : null}
          </span>
        </div>

        <ol className="m-0 list-none px-4 py-4">
          {kept.map((entry, i) => (
            <Row
              key={i}
              entry={entry}
              canRollBack={i > 0 && i < last && i !== head}
              onRollBack={() => setRolledTo(i)}
            />
          ))}
          {branch.length > 0 && (
            <li className="mt-2 border-l-2 border-dashed border-machine pl-3">
              <div className="flex flex-wrap items-center justify-between gap-2 py-1">
                <p className="m-0 text-sm text-muted">
                  Rolled back to <span className="font-mono text-ink">{snapshot}</span>. These{" "}
                  {branch.length} steps stay on a side branch.
                </p>
                <button
                  type="button"
                  onClick={() => setRolledTo(null)}
                  className="rounded-md border border-rule bg-panel px-2.5 py-1 text-sm hover:border-muted"
                >
                  Roll forward
                </button>
              </div>
              <ol className="m-0 list-none p-0 opacity-45" aria-label="Side branch">
                {branch.map((entry, i) => (
                  <Row key={i} entry={entry} canRollBack={false} onRollBack={() => {}} />
                ))}
              </ol>
            </li>
          )}
        </ol>
      </div>
      <figcaption className="mt-3 text-sm text-muted">
        Try it: select “Roll back here” on any step to rewind the machine's workspace with the
        thread.
      </figcaption>
    </figure>
  );
}

function Row({
  entry,
  canRollBack,
  onRollBack,
}: {
  entry: Entry;
  canRollBack: boolean;
  onRollBack: () => void;
}) {
  return (
    <li className="group grid grid-cols-[5.5rem_1fr] gap-3 py-2">
      <div className="flex flex-col items-start gap-1 pt-0.5">
        <span className="text-xs text-muted">{entry.kind === "you" ? "you" : "agent"}</span>
        {canRollBack && (
          <button
            type="button"
            onClick={onRollBack}
            className="-ml-1 cursor-pointer rounded px-1 text-left text-xs leading-tight text-agent transition-opacity hover:underline sm:opacity-55 sm:group-hover:opacity-100 sm:focus-visible:opacity-100"
          >
            Roll back here
          </button>
        )}
      </div>
      <div className="min-w-0">
        {entry.kind === "tool" ? (
          <div className="rounded-md bg-bg px-2.5 py-1.5 font-mono text-[0.78rem] leading-relaxed">
            <div className="break-words">
              <span className="text-muted">{entry.tool}</span> {entry.command}
            </div>
            <div className="flex flex-wrap justify-between gap-x-3 text-muted">
              <span>{entry.result}</span>
              <span>
                snapshot <span className="text-ink">{entry.snapshot}</span>
              </span>
            </div>
          </div>
        ) : (
          <p className="m-0 text-[0.92rem] leading-snug">{entry.text}</p>
        )}
      </div>
    </li>
  );
}
