import type { components } from "@/api/cluster";

type DeviceInfo = components["schemas"]["DeviceInfo"];

const osNames: Record<string, string> = {
  macos: "macOS",
  ios: "iOS",
  linux: "Linux",
  windows: "Windows",
  android: "Android",
  freebsd: "FreeBSD",
};

// Apple's model identifiers (`MacBookPro18,3`, `iPhone17,1`) by family.
const appleFamilies: [RegExp, string][] = [
  [/^iPhone/, "iPhone"],
  [/^iPad/, "iPad"],
  [/^iPod/, "iPod touch"],
  [/^MacBookPro/, "MacBook Pro"],
  [/^MacBookAir/, "MacBook Air"],
  [/^MacBook/, "MacBook"],
  [/^Macmini/, "Mac mini"],
  [/^MacPro/, "Mac Pro"],
  [/^iMac/, "iMac"],
  [/^Mac\d/, "Mac"],
];

/** A hardware model as a person names it: `iPhone` for `iPhone17,1`. */
export function deviceModel(model: string | null | undefined): string | undefined {
  if (!model) return undefined;
  return appleFamilies.find(([re]) => re.test(model))?.[1] ?? model;
}

/** `macOS 26.1`; a Linux distribution's own name, which already says it. */
export function deviceOs(info: Pick<DeviceInfo, "os" | "os_version">): string | undefined {
  const os = info.os ? (osNames[info.os] ?? info.os) : undefined;
  const version = info.os_version ?? undefined;
  if (version && /\s/.test(version)) return version;
  return [os, version].filter(Boolean).join(" ") || undefined;
}

/** What a device says it is, in a line: `iPhone · iOS 26.1 · pocket`. */
export function deviceSummary(info: DeviceInfo | null | undefined): string {
  if (!info) return "";
  return [deviceModel(info.model), deviceOs(info), info.hostname].filter(Boolean).join(" · ");
}
