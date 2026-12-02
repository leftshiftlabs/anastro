import { useState } from "react";
import { type IsoArch, isoArches, isoUrl, latestVersion, releasesUrl } from "../links";

export function DownloadIso() {
  const [arch, setArch] = useState<IsoArch>("x86_64");
  return (
    <div className="flex flex-col items-start gap-1.5">
      <div className="flex rounded-full border border-transparent bg-kelp-100 text-kelp-0">
        <a href={isoUrl(arch)} className="rounded-l-full py-2.5 pr-4 pl-5 font-medium hover:opacity-90 focus-visible:outline-offset-2">
          Download ISO
        </a>
        <label className="relative flex items-center border-l border-bg/25">
          <span className="sr-only">Architecture</span>
          <select
            value={arch}
            onChange={(e) => setArch(e.target.value as IsoArch)}
            className="h-full cursor-pointer appearance-none bg-transparent py-2.5 pr-9 pl-3 font-mono text-sm text-bg hover:opacity-90 focus-visible:rounded-r-full focus-visible:outline-offset-2"
          >
            {isoArches.map((a) => (
              <option key={a} value={a} className="bg-bg text-ink">
                {a}
              </option>
            ))}
          </select>
          <svg
            aria-hidden
            viewBox="0 0 12 12"
            className="pointer-events-none absolute right-4 size-3 fill-current"
          >
            <path d="M2.5 4.5 6 8l3.5-3.5z" />
          </svg>
        </label>
      </div>
      <a href={releasesUrl} className="font-mono text-[0.7rem] text-muted hover:text-ink">
        v{latestVersion} · all releases &amp; checksums
      </a>
    </div>
  );
}
