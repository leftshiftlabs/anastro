export const docsUrl = (import.meta.env.VITE_DOCS_URL ?? "https://docs.anastro.dev").replace(/\/$/, "");
export const githubUrl = "https://github.com/leftshiftlabs/anastro";
export const releasesUrl = `${githubUrl}/releases`;
export const latestVersion = "0.0.3";
export const isoArches = ["x86_64", "aarch64"] as const;
export type IsoArch = (typeof isoArches)[number];
export const isoUrl = (arch: IsoArch) =>
  `${releasesUrl}/download/v${latestVersion}/anastro-${latestVersion}-${arch}.iso`;
