import { McpCatalog } from "@/components/mcp-catalog";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useSearch } from "@tanstack/react-router";
import {
  CircleAlert,
  CircleCheck,
  Plug,
  Plus,
  Power,
  Trash2,
  Wrench,
} from "lucide-react";
import { useState } from "react";
import { ApiError, api, call, errorMessage } from "@/api/client";
import { mcpServersQuery, mcpToolsQuery } from "@/api/queries";
import type { McpProbe, McpServer, Org, Project } from "@/api/types";
import { Confirm } from "@/components/confirm";
import { Choice, CodeBox } from "@/components/page";
import {
  Field,
  SettingsEmpty,
  SettingsLoading,
  SettingsRow,
  SettingsSection,
} from "@/components/settings-layout";
import { ErrorOrStepUp } from "@/components/step-up";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogPanel,
  DialogPopup,
  DialogTitle,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Spinner } from "@/components/ui/spinner";
import { ago } from "@/lib/format";
import { useCurrent } from "@/lib/org";
import { report, SettingsPage } from "./settings";

export type McpSearch = { mcp_connected?: string; mcp_error?: string };

const auths = ["none", "header", "user_header", "oauth"] as const;
type Auth = (typeof auths)[number];

const manages = (org: Org) => org.role === "owner" || org.role === "admin";

const authName: Record<string, string> = {
  none: "No authentication",
  header: "Shared header",
  user_header: "Header, per user",
  oauth: "OAuth, per user",
};

/** Where you stand with a server, as a badge. */
const statuses: Record<
  string,
  { label: string; tone: "success" | "warning" | "secondary" }
> = {
  ready: { label: "Ready", tone: "success" },
  connected: { label: "Connected", tone: "success" },
  needs_auth: { label: "Needs authorization", tone: "warning" },
  not_connected: { label: "Not connected", tone: "secondary" },
};

/** Settings → Connectors (§19.9): the org's remote MCP servers that threads use, your connection to each, and their tools. */
export function McpSettings() {
  const search = useSearch({ strict: false }) as McpSearch;
  const { org } = useCurrent();
  return (
    <SettingsPage title="Connectors">
      <SettingsSection
        title="Use Anastro from another app"
        description="Connect an MCP client to your cluster. Sign in and select the projects and tools it may use. Revoke access in Settings → API tokens."
      >
        {window.location.protocol === "https:" ? (
          <CodeBox>{`${window.location.origin}/mcp`}</CodeBox>
        ) : (
          <p className="text-xs text-muted-foreground">
            Use your cluster's HTTPS UI address followed by /mcp. Open that
            address to authorize the client.
          </p>
        )}
      </SettingsSection>
      {search.mcp_connected && (
        <Alert variant="success" role="status">
          <CircleCheck />
          <AlertDescription>
            Connected {search.mcp_connected}. Threads acting as you can use its
            tools.
          </AlertDescription>
        </Alert>
      )}
      {search.mcp_error && (
        <Alert variant="error">
          <CircleAlert />
          <AlertDescription>
            Connecting didn't finish: {search.mcp_error}
          </AlertDescription>
        </Alert>
      )}
      {org ? (
        <Servers org={org} />
      ) : (
        <SettingsSection title="Servers">
          <SettingsLoading />
        </SettingsSection>
      )}
    </SettingsPage>
  );
}

function Servers({ org }: { org: Org }) {
  const servers = useQuery(mcpServersQuery(org.id));
  const { projects } = useCurrent();
  const [adding, setAdding] = useState(false);
  const admin = manages(org);
  if (servers.error instanceof ApiError && servers.error.status === 503)
    return <Disabled message={servers.error.message} />;
  const inOrg = projects.filter((p) => p.org_id === org.id);
  return (
    <>
      <SettingsSection
        title="Servers"
        icon={<Plug className="size-4 text-muted-foreground" />}
        description={`Remote MCP servers ${org.name}'s threads can use as tools. A thread calls them as the person it acts for; their credentials stay on the control plane.`}
        headerAction={
          admin && (
            <Button size="xs" onClick={() => setAdding(true)}>
              <Plus /> Add server
            </Button>
          )
        }
      >
        {servers.isPending ? (
          <SettingsLoading />
        ) : servers.isError ? (
          <SettingsEmpty>{errorMessage(servers.error)}</SettingsEmpty>
        ) : servers.data.length === 0 ? (
          <SettingsEmpty>
            No connectors yet.{" "}
            {admin
              ? "Add one by its URL, such as Linear's or Sentry's."
              : `An owner or admin of ${org.name} adds them.`}
          </SettingsEmpty>
        ) : (
          servers.data.map((s) => (
            <Server
              key={s.id}
              org={org}
              server={s}
              admin={admin}
              projects={inOrg}
            />
          ))
        )}
      </SettingsSection>
      <AddDialog
        org={org}
        projects={inOrg}
        open={adding}
        onClose={() => setAdding(false)}
      />
    </>
  );
}

function Disabled({ message }: { message: string }) {
  return (
    <SettingsSection
      title="Connectors aren't available"
      icon={<Power className="size-4 text-muted-foreground" />}
    >
      <SettingsRow
        title="This cluster has no integrations key"
        description={message}
        data-testid="mcp-disabled"
      >
        <div className="mt-3 space-y-3 text-xs text-muted-foreground">
          <p>
            MCP credentials are sealed with the{" "}
            <code className="text-foreground">integrations/kek</code> secret,
            which{" "}
            <code className="text-foreground">
              anastroctl cluster bundle init
            </code>{" "}
            generates.
          </p>
        </div>
      </SettingsRow>
    </SettingsSection>
  );
}

function Server({
  org,
  server: s,
  admin,
  projects,
}: {
  org: Org;
  server: McpServer;
  admin: boolean;
  projects: Project[];
}) {
  const qc = useQueryClient();
  const [open, setOpen] = useState(false);
  const [editing, setEditing] = useState(false);
  const [credential, setCredential] = useState(false);
  const usable = s.status === "ready" || s.status === "connected";
  const tools = useQuery({ ...mcpToolsQuery(org.id, s.id), enabled: usable });
  const refresh = () =>
    void qc.invalidateQueries({ queryKey: ["mcp", org.id] });
  const connect = useMutation({
    mutationFn: () =>
      call(
        api.POST("/v1/mcp-servers/{id}/connect", {
          params: { path: { id: s.id } },
          body: { return_to: "/settings/mcp" },
        }),
      ),
    onSuccess: (r) => window.location.assign(r.authorization_url),
    onError: report(`Connecting ${s.name}`),
  });
  const disconnect = useMutation({
    mutationFn: () =>
      call(
        api.DELETE("/v1/mcp-servers/{id}/connection", {
          params: { path: { id: s.id } },
        }),
      ),
    onSuccess: refresh,
    onError: report(`Disconnecting ${s.name}`),
  });
  const remove = useMutation({
    mutationFn: () =>
      call(
        api.DELETE("/v1/mcp-servers/{id}", { params: { path: { id: s.id } } }),
      ),
    onSuccess: refresh,
    onError: report(`Removing ${s.name}`),
  });
  const failed = usable && tools.isError;
  const status = failed
    ? { label: "Error", tone: "error" as const }
    : (statuses[s.status] ?? statuses.not_connected);
  const names = new Map(projects.map((p) => [p.id, p.display_name]));
  const facts = [
    s.url,
    authName[s.auth] ?? s.auth,
    s.server_name &&
      `${s.server_name}${s.server_version ? ` ${s.server_version}` : ""}`,
    s.projects.length > 0
      ? `for ${s.projects.map((p) => names.get(p) ?? p).join(", ")}`
      : "every project",
    s.connected_at && `connected ${ago(s.connected_at)}`,
  ].filter(Boolean);
  return (
    <SettingsRow
      data-testid={`mcp-${s.name}`}
      title={
        <>
          <span className="truncate font-mono">{s.name}</span>
          <Badge variant={status.tone}>{status.label}</Badge>
        </>
      }
      description={facts.join(" · ")}
      status={
        (s.status === "needs_auth" || failed) && (
          <span className="block text-warning-foreground">
            {failed
              ? errorMessage(tools.error)
              : `Your authorization stopped working${s.status_detail ? ` (${s.status_detail})` : ""}: threads acting as you can't use it until you reconnect.`}
          </span>
        )
      }
      control={
        <>
          {s.auth === "oauth" && (
            <Button
              size="xs"
              variant={s.status === "connected" ? "outline" : "default"}
              disabled={connect.isPending}
              onClick={() => connect.mutate()}
            >
              {connect.isPending && <Spinner />}
              {s.status === "not_connected" ? "Connect" : "Reconnect"}
            </Button>
          )}
          {["oauth", "user_header"].includes(s.auth) &&
            s.status !== "not_connected" && (
              <Button
                size="xs"
                variant="ghost"
                disabled={disconnect.isPending}
                onClick={() => disconnect.mutate()}
              >
                Disconnect
              </Button>
            )}
          {usable && (
            <Button
              size="xs"
              variant="ghost"
              aria-expanded={open}
              onClick={() => setOpen(!open)}
            >
              <Wrench /> Tools{tools.data ? ` (${tools.data.length})` : ""}
            </Button>
          )}
          {s.auth === "user_header" && (
            <Button size="xs" onClick={() => setCredential(true)}>
              {usable ? "Change credential" : "Connect"}
            </Button>
          )}
          {admin && (
            <Button size="xs" variant="ghost" onClick={() => setEditing(true)}>
              Edit
            </Button>
          )}
          {admin && (
            <Confirm
              title={`Remove ${s.name}?`}
              description="Threads lose its tools, and everyone's connection to it is deleted."
              action="Remove"
              onConfirm={() => remove.mutate()}
              trigger={
                <Button
                  size="icon-xs"
                  variant="ghost-destructive"
                  aria-label={`Remove ${s.name}`}
                >
                  <Trash2 />
                </Button>
              }
            />
          )}
        </>
      }
    >
      <AddDialog
        org={org}
        projects={projects}
        server={s}
        open={editing}
        onClose={() => setEditing(false)}
      />
      <HeaderDialog
        server={s}
        open={credential}
        onClose={() => setCredential(false)}
        refresh={refresh}
      />
      {open && usable && <McpCatalog server={s.id} />}
      {open && usable && (
        <div className="mt-3">
          {tools.isPending ? (
            <Spinner />
          ) : tools.data && tools.data.length > 0 ? (
            <ul className="space-y-1.5" aria-label={`${s.name} tools`}>
              {tools.data.map((t) => (
                <li key={t.name} className="text-xs">
                  <code className="text-foreground">{t.tool}</code>
                  {t.description && (
                    <span className="text-muted-foreground">
                      {" "}
                      · {t.description}
                    </span>
                  )}
                </li>
              ))}
            </ul>
          ) : (
            !tools.isError && (
              <p className="text-xs text-muted-foreground">
                It offers no tools.
              </p>
            )
          )}
        </div>
      )}
    </SettingsRow>
  );
}

/** Add a server: its URL (and a header, if it takes one) is probed first, then named. */
function AddDialog({
  org,
  projects,
  server,
  open,
  onClose,
}: {
  org: Org;
  projects: Project[];
  server?: McpServer;
  open: boolean;
  onClose(): void;
}) {
  const qc = useQueryClient();
  const [url, setUrl] = useState("");
  const [headerName, setHeaderName] = useState("Authorization");
  const [headerValue, setHeaderValue] = useState("");
  const [probe, setProbe] = useState<McpProbe>();
  const [name, setName] = useState("");
  const [auth, setAuth] = useState<Auth>("none");
  const [clientId, setClientId] = useState("");
  const [clientSecret, setClientSecret] = useState("");
  const [only, setOnly] = useState<string[]>([]);
  const [opened, setOpened] = useState(false);
  if (open !== opened) {
    setOpened(open);
    if (open) {
      setUrl(server?.url ?? "");
      setHeaderValue("");
      setProbe(
        server
          ? {
              reachable: true,
              auth_required: server.auth === "oauth",
              oauth: server.auth === "oauth",
              registration: false,
              suggested_name: server.name,
              suggested_auth: server.auth,
            }
          : undefined,
      );
      setName(server?.name ?? "");
      setAuth((server?.auth ?? "none") as Auth);
      setClientId("");
      setClientSecret("");
      setOnly(server?.projects ?? []);
    }
  }
  const header = headerValue.trim()
    ? { name: headerName.trim(), value: headerValue }
    : undefined;
  const probing = useMutation({
    mutationFn: () =>
      call(
        api.POST("/v1/orgs/{org}/mcp-servers/probe", {
          params: { path: { org: org.id } },
          body: { url: url.trim(), header },
        }),
      ),
    onSuccess: (p) => {
      setProbe(p);
      setName(p.suggested_name);
      setAuth(p.suggested_auth as Auth);
    },
  });
  const add = useMutation({
    mutationFn: () => {
      const body = {
        name: name.trim(),
        url: url.trim(),
        auth,
        header: auth === "header" ? header : undefined,
        client_id:
          auth === "oauth" && clientId.trim() ? clientId.trim() : undefined,
        client_secret:
          auth === "oauth" && clientSecret ? clientSecret : undefined,
        projects: only,
      };
      if (server)
        return call(
          api.PATCH("/v1/mcp-servers/{id}", {
            params: { path: { id: server.id } },
            body,
          }),
        );
      return call(
        api.POST("/v1/orgs/{org}/mcp-servers", {
          params: { path: { org: org.id } },
          body,
        }),
      );
    },
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ["mcp", org.id] });
      onClose();
    },
  });
  const ready =
    probe &&
    (probe.reachable ||
      probe.oauth ||
      (auth === "user_header" && probe.auth_required));
  return (
    <Dialog open={open} onOpenChange={(o) => !o && onClose()}>
      <DialogPopup className="max-w-lg">
        <DialogHeader>
          <DialogTitle>
            {server ? `Edit ${server.name}` : "Add a connector"}
          </DialogTitle>
          <DialogDescription>
            For {org.name}. Its Streamable HTTP or legacy HTTP+SSE endpoint.
            Anastro checks it before saving.
          </DialogDescription>
        </DialogHeader>
        <form
          className="flex min-h-0 flex-col"
          onSubmit={(e) => {
            e.preventDefault();
            if (ready) add.mutate();
            else probing.mutate();
          }}
        >
          <DialogPanel className="space-y-4">
            <Field label="URL">
              <Input
                aria-label="URL"
                type="url"
                font="mono"
                placeholder="https://mcp.linear.app/mcp"
                value={url}
                onChange={(e) => {
                  setUrl(e.target.value);
                  setProbe(undefined);
                }}
              />
            </Field>
            <Field
              label="Header (optional)"
              hint={
                server?.auth === "header"
                  ? "Leave blank to keep the stored header. Supply it again when changing the URL."
                  : "A key everyone in the org shares, sent with every request. Leave it empty for OAuth."
              }
            >
              <div className="flex gap-2">
                <Input
                  aria-label="Header name"
                  className="w-40"
                  value={headerName}
                  onChange={(e) => setHeaderName(e.target.value)}
                />
                <Input
                  aria-label="Header value"
                  type="password"
                  autoComplete="off"
                  placeholder="Bearer …"
                  value={headerValue}
                  onChange={(e) => {
                    setHeaderValue(e.target.value);
                    setProbe(undefined);
                  }}
                />
              </div>
            </Field>
            {probe && <ProbeResult probe={probe} />}
            {probe?.auth_required && !ready && (
              <Button variant="outline" onClick={() => setAuth("user_header")}>
                Use per-user header credentials
              </Button>
            )}
            {ready && (
              <>
                <Field
                  label="Name"
                  hint="Lowercase letters, digits and dashes. Its tools are mcp__<name>__<tool>."
                >
                  <Input
                    aria-label="Name"
                    font="mono"
                    value={name}
                    onChange={(e) => setName(e.target.value)}
                  />
                </Field>
                <Field label="Authentication">
                  <Choice<Auth>
                    label="Authentication"
                    value={auth}
                    onChange={setAuth}
                    options={auths.map((a) => [a, authName[a]!] as const)}
                  />
                </Field>
                {auth === "oauth" && !probe.registration && (
                  <Field
                    label="Client ID"
                    hint="Its authorization server doesn't register clients itself: register one there, with the redirect URI below."
                  >
                    <Input
                      aria-label="Client ID"
                      font="mono"
                      value={clientId}
                      onChange={(e) => setClientId(e.target.value)}
                    />
                    <CodeBox>{`${window.location.origin}/v1/mcp/oauth/callback`}</CodeBox>
                  </Field>
                )}
                {auth === "oauth" && (
                  <Field
                    label="Client secret (optional)"
                    hint={
                      server
                        ? "Leave blank to keep the stored secret. Changes disconnect existing accounts."
                        : "Only for a confidential client registered by hand."
                    }
                  >
                    <Input
                      aria-label="Client secret"
                      type="password"
                      autoComplete="off"
                      value={clientSecret}
                      onChange={(e) => setClientSecret(e.target.value)}
                    />
                  </Field>
                )}
                {projects.length > 0 && (
                  <fieldset className="flex min-w-0 flex-col gap-1.5">
                    <legend className="mb-1.5 text-xs font-medium text-foreground">
                      Projects
                    </legend>
                    <div className="flex flex-wrap gap-3">
                      {projects.map((p) => (
                        <label
                          key={p.id}
                          className="flex items-center gap-1.5 text-sm"
                        >
                          <input
                            type="checkbox"
                            checked={only.includes(p.id)}
                            onChange={(e) =>
                              setOnly(
                                e.target.checked
                                  ? [...only, p.id]
                                  : only.filter((x) => x !== p.id),
                              )
                            }
                          />
                          {p.display_name}
                        </label>
                      ))}
                    </div>
                    <span className="text-xs text-muted-foreground">
                      None checked: every project in the org can use it.
                    </span>
                  </fieldset>
                )}
              </>
            )}
            <ErrorOrStepUp
              error={probing.error ?? add.error}
              retry={() => (ready ? add.mutate() : probing.mutate())}
            />
          </DialogPanel>
          <DialogFooter variant="bare">
            <Button variant="ghost" onClick={onClose}>
              Cancel
            </Button>
            <Button
              type="submit"
              disabled={
                probing.isPending ||
                add.isPending ||
                !url.trim() ||
                (ready && !name.trim())
              }
            >
              {(probing.isPending || add.isPending) && <Spinner />}
              {ready ? (server ? "Save changes" : "Add server") : "Check"}
            </Button>
          </DialogFooter>
        </form>
      </DialogPopup>
    </Dialog>
  );
}

function ProbeResult({ probe: p }: { probe: McpProbe }) {
  const ok = p.reachable || p.oauth;
  const what = p.reachable
    ? `${p.server_name ?? "It"} answered${p.server_version ? ` (${p.server_version})` : ""}.`
    : p.oauth
      ? `It asks for authorization, from ${p.issuer}. Each person connects their own account.`
      : `It didn't answer${p.error ? `: ${p.error}` : "."}`;
  return (
    <p
      role="status"
      className={`flex items-start gap-1.5 text-xs ${ok ? "text-success-foreground" : "text-error-foreground"}`}
    >
      {ok ? (
        <CircleCheck className="mt-px size-3.5 shrink-0" />
      ) : (
        <CircleAlert className="mt-px size-3.5 shrink-0" />
      )}
      {what}
    </p>
  );
}

function HeaderDialog({
  server,
  open,
  onClose,
  refresh,
}: {
  server: McpServer;
  open: boolean;
  onClose(): void;
  refresh(): void;
}) {
  const [name, setName] = useState("Authorization");
  const [value, setValue] = useState("");
  const save = useMutation({
    mutationFn: () =>
      call(
        api.PUT("/v1/mcp-servers/{id}/connection", {
          params: { path: { id: server.id } },
          body: { name, value },
        }),
      ),
    onSuccess: () => {
      setValue("");
      refresh();
      onClose();
    },
  });
  return (
    <Dialog
      open={open}
      onOpenChange={(v) => {
        if (!v) {
          setValue("");
          onClose();
        }
      }}
    >
      <DialogPopup>
        <DialogHeader>
          <DialogTitle>Connect {server.name}</DialogTitle>
          <DialogDescription>
            Your header is sealed and used only for you and threads acting as
            you.
          </DialogDescription>
        </DialogHeader>
        <form
          onSubmit={(e) => {
            e.preventDefault();
            save.mutate();
          }}
        >
          <DialogPanel className="space-y-3">
            <Field label="Header name">
              <Input
                aria-label="Your header name"
                value={name}
                onChange={(e) => setName(e.target.value)}
              />
            </Field>
            <Field label="Header value">
              <Input
                aria-label="Your header value"
                type="password"
                autoComplete="off"
                value={value}
                onChange={(e) => setValue(e.target.value)}
              />
            </Field>
            <ErrorOrStepUp error={save.error} retry={() => save.mutate()} />
          </DialogPanel>
          <DialogFooter>
            <Button variant="ghost" onClick={onClose}>
              Cancel
            </Button>
            <Button type="submit" disabled={save.isPending || !value}>
              Connect
            </Button>
          </DialogFooter>
        </form>
      </DialogPopup>
    </Dialog>
  );
}
