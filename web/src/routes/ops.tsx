import { useQuery } from "@tanstack/react-query";
import { errorMessage } from "@/api/client";
import { hostsQuery } from "@/api/queries";
import { Rows } from "@/components/ui/skeleton";
import { ago, bytes } from "@/lib/format";

function Page({ title, children }: { title: string; children: React.ReactNode }) {
  return (
    <>
      <header className="flex h-11 items-center border-b px-4">
        <h1 className="font-medium">{title}</h1>
      </header>
      <div className="min-h-0 flex-1 overflow-auto">{children}</div>
    </>
  );
}

/** Ops → Fleet (§15.3): the hosts machines run on. Needs `cluster:viewer`. */
export function Fleet() {
  const hosts = useQuery(hostsQuery);
  return (
    <Page title="Fleet">
      {hosts.isPending ? (
        <div className="p-4">
          <Rows />
        </div>
      ) : hosts.isError ? (
        <p className="p-4 text-muted-foreground">{errorMessage(hosts.error)}</p>
      ) : hosts.data.length === 0 ? (
        <p className="p-6 text-center text-muted-foreground">No worker hosts have registered.</p>
      ) : (
        <table className="w-full text-left text-xs">
          <thead className="text-muted-foreground">
            <tr className="border-b">
              {["Node", "State", "Machines", "Allocated", "Free", "Taints", "Last heartbeat"].map((h) => (
                <th key={h} className="px-3 py-2 font-medium">
                  {h}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {hosts.data.map((h) => (
              <tr key={h.id} className="border-b">
                <td className="px-3 py-2 font-medium">
                  {h.node}
                  {h.converged && <span className="ml-1 text-muted-foreground">(converged)</span>}
                </td>
                <td className="px-3 py-2">
                  {h.state}
                  {h.cordoned && " · cordoned"}
                </td>
                <td className="px-3 py-2">{h.machines}</td>
                <td className="px-3 py-2">
                  {h.allocated.cpus} CPU · {bytes(h.allocated.memory_bytes)}
                </td>
                <td className="px-3 py-2">{h.free ? `${h.free.cpus} CPU · ${bytes(h.free.memory_bytes)}` : "—"}</td>
                <td className="px-3 py-2 font-mono">{h.taints.join(", ") || "—"}</td>
                <td className="px-3 py-2">{ago(h.last_heartbeat)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </Page>
  );
}
