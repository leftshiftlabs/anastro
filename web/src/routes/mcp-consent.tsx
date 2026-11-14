import { useMutation, useQuery } from "@tanstack/react-query";
import { useSearch } from "@tanstack/react-router";
import { useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import { projectsQuery, whoamiQuery } from "@/api/queries";
import { Button } from "@/components/ui/button";
import { SignIn } from "./sign-in";

export function McpConsentPage() {
  const id =
    (useSearch({ strict: false }) as { request?: string }).request ?? "";
  const me = useQuery(whoamiQuery);
  if (me.isPending) return <p className="p-6">Loading your account…</p>;
  if (me.data?.kind !== "user")
    return (
      <SignIn returnTo={`/mcp/consent?request=${encodeURIComponent(id)}`} />
    );
  return <Consent key={id} id={id} />;
}
function Consent({ id }: { id: string }) {
  const request = useQuery({
    queryKey: ["mcp-consent", id],
    queryFn: () =>
      call(api.GET("/v1/mcp/consent/{id}", { params: { path: { id } } })),
  });
  const projects = useQuery(projectsQuery);
  const [selected, setSelected] = useState<string[]>([]);
  const [excluded, setExcluded] = useState<string[]>([]);
  const decide = useMutation({
    mutationFn: (approve: boolean) =>
      call(
        api.POST("/v1/mcp/consent/{id}", {
          params: { path: { id } },
          body: {
            approve,
            projects: selected,
            scopes:
              request.data?.scopes.filter((s) => !excluded.includes(s)) ?? [],
          },
        }),
      ),
    onSuccess: (r) => window.location.assign(r.redirect_uri),
  });
  return (
    <main className="mx-auto max-w-xl space-y-4 p-6">
      <h1 className="text-xl font-semibold">Connect an MCP client</h1>
      {request.data && (
        <>
          <p>
            <strong>{request.data.client_name}</strong> requests access to
            Anastro. This name was supplied by the client.
          </p>
          <p className="break-all text-sm">
            Returns to {request.data.redirect_uri}
          </p>
          <p>
            Select the projects and tools it may use for the next hour. It acts
            as you, within your current roles. Revoke its token in Settings →
            API tokens.
          </p>
          <fieldset className="space-y-2">
            <legend>Projects</legend>
            {projects.data?.map((p) => (
              <label className="block" key={p.id}>
                <input
                  type="checkbox"
                  checked={selected.includes(p.id)}
                  onChange={(e) =>
                    setSelected(
                      e.target.checked
                        ? [...selected, p.id]
                        : selected.filter((id) => id !== p.id),
                    )
                  }
                />{" "}
                {p.display_name}
              </label>
            ))}
          </fieldset>
          <fieldset className="space-y-2">
            <legend>Tools</legend>
            {request.data.scopes.map((scope) => (
              <label className="block" key={scope}>
                <input
                  type="checkbox"
                  checked={!excluded.includes(scope)}
                  onChange={(e) =>
                    setExcluded(
                      e.target.checked
                        ? excluded.filter((s) => s !== scope)
                        : [...excluded, scope],
                    )
                  }
                />{" "}
                <code>{scope}</code>
              </label>
            ))}
          </fieldset>
          <div className="flex gap-2">
            <Button
              disabled={decide.isPending || selected.length === 0}
              onClick={() => decide.mutate(true)}
            >
              Allow selected access
            </Button>
            <Button
              variant="outline"
              disabled={decide.isPending}
              onClick={() => decide.mutate(false)}
            >
              Deny
            </Button>
          </div>
        </>
      )}
      {(request.error || decide.error) && (
        <p role="alert">{errorMessage(request.error ?? decide.error)}</p>
      )}
    </main>
  );
}
