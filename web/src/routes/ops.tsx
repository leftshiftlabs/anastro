import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, call, errorMessage } from "@/api/client";
import { hostsQuery, sessionsQuery } from "@/api/queries";
import { notify } from "@/components/notices";
import { Button } from "@/components/ui/button";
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
        <p className="p-4 text-muted">{errorMessage(hosts.error)}</p>
      ) : hosts.data.length === 0 ? (
        <p className="p-6 text-center text-muted">No worker hosts have registered.</p>
      ) : (
        <table className="w-full text-left text-xs">
          <thead className="text-muted">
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
                  {h.converged && <span className="ml-1 text-muted">(converged)</span>}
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

/** Settings → Sessions (§18.2): your signed-in browsers. */
export function Sessions() {
  const sessions = useQuery(sessionsQuery);
  const qc = useQueryClient();
  const revoke = useMutation({
    mutationFn: (id: string) => call(api.DELETE("/v1/auth/sessions/{id}", { params: { path: { id } } })),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ["sessions"] }),
    onError: (e) => notify(`Signing out: ${e.message}`),
  });
  return (
    <Page title="Sessions">
      {sessions.isPending ? (
        <div className="p-4">
          <Rows />
        </div>
      ) : sessions.isError ? (
        <p className="p-4 text-muted">{errorMessage(sessions.error)}</p>
      ) : (
        <ul className="divide-y">
          {sessions.data.map((s) => (
            <li key={s.id} className="flex items-center gap-4 px-4 py-2">
              <div className="flex-1">
                <div className="font-medium">
                  {s.name}
                  {s.current && <span className="ml-2 text-xs text-accent">this browser</span>}
                </div>
                <div className="text-xs text-muted">
                  signed in {ago(s.created_at)} · last seen {ago(s.last_seen_at)}
                </div>
              </div>
              {!s.current && (
                <Button size="sm" onClick={() => revoke.mutate(s.id)}>
                  Sign out
                </Button>
              )}
            </li>
          ))}
        </ul>
      )}
    </Page>
  );
}
