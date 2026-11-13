import { QueryClientContext, useQuery } from "@tanstack/react-query";
import { use, useEffect, useState, type ReactNode } from "react";
import { machineFilesQuery, machineQuery, machinesQuery } from "@/api/queries";
import { base64Blob, MEDIA_LIMIT, mediaOf } from "@/lib/media";
import { useUi } from "@/lib/store";

export function workspaceImagePath(src: string): string | undefined {
  if (/^(?:[a-z][a-z\d+.-]*:|\/\/|#|\?)/i.test(src)) return;
  let path: string;
  try { path = decodeURIComponent(src).replace(/^\/workspace\//, "").replace(/^\.\//, ""); } catch { return; }
  if (!path || path.startsWith("/") || path.split("/").some((p) => !p || p === "." || p === "..")) return;
  return mediaOf(path)?.kind === "image" ? path : undefined;
}

export function ImageUnavailable({ name, detail }: { name: string; detail?: string }) {
  return <span className="inline-block rounded-md border bg-muted/40 px-2 py-1 text-xs text-muted-foreground">Image unavailable{ name ? ` · ${name}` : "" }{detail ? ` · ${detail}` : ""}</span>;
}

/** Read snapshots through the authenticated API, never relative to the browser's origin. */
export function WorkspaceImage({ path, name, children }: { path: string; name: string; children(src: string): ReactNode }) {
  const client = use(QueryClientContext);
  return client ? <MachineImage key={path} path={path} name={name}>{children}</MachineImage> : <ImageUnavailable name={name} />;
}

function MachineImage({ path, name, children }: { path: string; name: string; children(src: string): ReactNode }) {
  const thread = useUi((s) => s.thread);
  const selected = useUi((s) => s.inspector.machine);
  const machines = useQuery({ ...machinesQuery({ thread: thread ?? undefined }), enabled: !!thread });
  const list = machines.data;
  const id = thread ? list?.find((m) => m.id === selected)?.id ?? (list?.length === 1 ? list[0].id : undefined) : selected;
  const machine = useQuery({ ...machineQuery(id ?? ""), enabled: !!id });
  const head = machine.data?.head;
  const file = useQuery({ ...machineFilesQuery(id ?? "", head ?? "", path, MEDIA_LIMIT), enabled: !!id && !!head });
  const [url, setUrl] = useState<{ content: string; url: string }>();
  const content = file.data?.kind === "file" && !file.data.truncated ? file.data.content : undefined;
  useEffect(() => {
    if (!content) return;
    const url = URL.createObjectURL(base64Blob(content, mediaOf(path)!.mime));
    setUrl({ content, url });
    return () => URL.revokeObjectURL(url);
  }, [content, path]);
  if ((list && !id) || machines.isError || machine.isError || file.isError || (machine.data && !head) || (file.data && !content)) return <ImageUnavailable name={name} detail={list && !id ? "Choose its machine in the panel" : undefined} />;
  return url && url.content === content ? children(url.url) : <span role="status" className="inline-block text-xs text-muted-foreground">Loading {name}…</span>;
}
