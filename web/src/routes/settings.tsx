import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { KeyRound } from "lucide-react";
import { useState } from "react";
import { api, call, errorMessage, isStepUp } from "@/api/client";
import {
  apiTokensQuery,
  identitiesQuery,
  methodsQuery,
  passkeysQuery,
  projectsQuery,
  sessionsQuery,
} from "@/api/queries";
import { notify } from "@/components/notices";
import { Button } from "@/components/ui/button";
import { Rows } from "@/components/ui/skeleton";
import { providerLabel, registerPasskey, startOidc } from "@/lib/auth";
import { browserName } from "@/lib/browser";
import { ago } from "@/lib/format";
import { useCurrent } from "@/lib/org";
import { cancelled, passkeysSupported } from "@/lib/webauthn";

function Section({ title, children }: { title: string; children: React.ReactNode }) {
  return (
    <section className="border-b">
      <h2 className="px-4 pt-4 pb-2 font-medium">{title}</h2>
      {children}
    </section>
  );
}

/** A failure worth a notice: the step-up prompt explains itself. */
const report = (what: string) => (e: Error) => {
  if (!isStepUp(e) && !cancelled(e)) notify(`${what}: ${e.message}`);
};

/** Settings (§18.2): your passkeys, sign-in identities, approvals and sessions. */
export function Settings() {
  return (
    <>
      <header className="flex h-11 items-center border-b px-4">
        <h1 className="font-medium">Settings</h1>
      </header>
      <div className="min-h-0 flex-1 overflow-auto">
        <Passkeys />
        <Identities />
        <Approve />
        <InviteMembers />
        <ApiTokens />
        <Sessions />
      </div>
    </>
  );
}

function Passkeys() {
  const qc = useQueryClient();
  const passkeys = useQuery(passkeysQuery);
  const [name, setName] = useState(browserName());
  const refresh = () => void qc.invalidateQueries({ queryKey: ["passkeys"] });
  const add = useMutation({ mutationFn: () => registerPasskey(name), onSuccess: refresh, onError: report("Adding a passkey") });
  const rename = useMutation({
    mutationFn: ({ id, name }: { id: string; name: string }) =>
      call(api.PATCH("/v1/auth/passkeys/{id}", { params: { path: { id } }, body: { name } })),
    onSuccess: refresh,
    onError: report("Renaming"),
  });
  const remove = useMutation({
    mutationFn: (id: string) => call(api.DELETE("/v1/auth/passkeys/{id}", { params: { path: { id } } })),
    onSuccess: refresh,
    onError: report("Removing"),
  });
  return (
    <Section title="Passkeys">
      {passkeys.isPending ? (
        <div className="px-4 pb-4">
          <Rows n={2} />
        </div>
      ) : passkeys.isError ? (
        <p className="px-4 pb-4 text-muted-foreground">{errorMessage(passkeys.error)}</p>
      ) : (
        <ul className="divide-y">
          {passkeys.data.map((p) => (
            <li key={p.id} className="flex items-center gap-4 px-4 py-2" data-testid={`passkey-${p.name}`}>
              <KeyRound className="size-4 text-muted-foreground" />
              <div className="flex-1">
                <div className="font-medium">{p.name}</div>
                <div className="text-xs text-muted-foreground">
                  {p.rp_id} · added {ago(p.created_at)} · {p.last_used_at ? `used ${ago(p.last_used_at)}` : "never used"}
                </div>
              </div>
              <Button
                size="xs"
                variant="ghost"
                onClick={() => {
                  const name = window.prompt("Rename passkey", p.name)?.trim();
                  if (name && name !== p.name) rename.mutate({ id: p.id, name });
                }}
              >
                Rename
              </Button>
              <Button size="xs" variant="destructive-outline" onClick={() => remove.mutate(p.id)}>
                Remove
              </Button>
            </li>
          ))}
          {passkeys.data.length === 0 && <li className="px-4 py-2 text-muted-foreground">No passkeys yet.</li>}
        </ul>
      )}
      {passkeysSupported() && (
        <form
          className="flex items-center gap-2 px-4 py-3"
          onSubmit={(e) => {
            e.preventDefault();
            add.mutate();
          }}
        >
          <input
            aria-label="Passkey name"
            value={name}
            onChange={(e) => setName(e.target.value)}
            className="w-56 rounded-md border bg-background px-2 py-1"
          />
          <Button type="submit" variant="default" size="xs" disabled={add.isPending || !name.trim()}>
            Add a passkey
          </Button>
        </form>
      )}
    </Section>
  );
}

function Identities() {
  const qc = useQueryClient();
  const methods = useQuery(methodsQuery);
  const providers = methods.data?.oidc ?? [];
  const identities = useQuery({ ...identitiesQuery, enabled: providers.length > 0 });
  const link = useMutation({
    mutationFn: (provider: string) => startOidc(provider, "link", browserName(), "/settings"),
    onError: report("Linking"),
  });
  const unlink = useMutation({
    mutationFn: (id: string) => call(api.DELETE("/v1/auth/identities/{id}", { params: { path: { id } } })),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ["identities"] }),
    onError: report("Unlinking"),
  });
  if (providers.length === 0) return null;
  return (
    <Section title="Sign-in identities">
      <ul className="divide-y">
        {(identities.data ?? []).map((i) => (
          <li key={i.id} className="flex items-center gap-4 px-4 py-2">
            <div className="flex-1">
              <div className="font-medium">
                {providerLabel(i.provider)} · {i.email ?? i.subject}
              </div>
              <div className="text-xs text-muted-foreground">linked {ago(i.created_at)}</div>
            </div>
            <Button size="xs" variant="destructive-outline" onClick={() => unlink.mutate(i.id)}>
              Unlink
            </Button>
          </li>
        ))}
      </ul>
      <div className="flex gap-2 px-4 py-3">
        {providers.map((p) => (
          <Button variant="outline" key={p.name} size="xs" onClick={() => link.mutate(p.name)}>
            Link {providerLabel(p.name)}
          </Button>
        ))}
      </div>
    </Section>
  );
}

/** Approve a new device or browser by its code: a sensitive action (§18.3). */
function Approve() {
  const [code, setCode] = useState("");
  const [done, setDone] = useState<string>();
  const approve = useMutation({
    mutationFn: (what: "device" | "browser") =>
      what === "device"
        ? call(api.POST("/v1/auth/device-logins/approve", { body: { code } })).then((d) => `device ${d.name}`)
        : call(api.POST("/v1/auth/web-logins/approve", { body: { code } })).then((b) => `browser ${b.name}`),
    onSuccess: (what) => {
      setDone(`Approved ${what}.`);
      setCode("");
    },
    onError: report("Approving"),
  });
  return (
    <Section title="Approve a device or browser">
      <form className="flex items-center gap-2 px-4 pb-3" onSubmit={(e) => e.preventDefault()}>
        <input
          aria-label="Code"
          placeholder="KQ7-4MZ"
          value={code}
          onChange={(e) => {
            setDone(undefined);
            setCode(e.target.value);
          }}
          className="w-32 rounded-md border bg-background px-2 py-1 font-mono uppercase"
        />
        <Button variant="outline" size="xs" disabled={!code.trim() || approve.isPending} onClick={() => approve.mutate("device")}>
          Approve device
        </Button>
        <Button variant="outline" size="xs" disabled={!code.trim() || approve.isPending} onClick={() => approve.mutate("browser")}>
          Approve browser
        </Button>
        {done && <span className="text-xs text-primary">{done}</span>}
      </form>
    </Section>
  );
}

/** Invite someone to the current org by email: a link to send them (§18.3). */
function InviteMembers() {
  const { org } = useCurrent();
  const [email, setEmail] = useState("");
  const [role, setRole] = useState("member");
  const invite = useMutation({
    mutationFn: (org: string) => call(api.POST("/v1/orgs/{org}/invites", { params: { path: { org } }, body: { email, role } })),
    onSuccess: () => setEmail(""),
    onError: report("Inviting"),
  });
  if (!org || org.personal || !(org.role === "owner" || org.role === "admin")) return null;
  const sent = invite.data;
  const link = sent && (sent.url ?? window.location.origin + (sent.link ?? ""));
  return (
    <Section title={`Invite to ${org.name}`}>
      <form
        className="flex items-center gap-2 px-4 pb-3"
        onSubmit={(e) => {
          e.preventDefault();
          invite.mutate(org.id);
        }}
      >
        <input
          aria-label="Email"
          type="email"
          placeholder="alice@example.com"
          value={email}
          onChange={(e) => setEmail(e.target.value)}
          className="w-56 rounded-md border bg-background px-2 py-1"
        />
        <select
          aria-label="Role"
          value={role}
          onChange={(e) => setRole(e.target.value)}
          className="rounded-md border bg-background px-2 py-1"
        >
          {["owner", "admin", "member", "viewer"].map((r) => (
            <option key={r}>{r}</option>
          ))}
        </select>
        <Button variant="outline" type="submit" size="xs" disabled={!email.trim() || invite.isPending}>
          Invite
        </Button>
      </form>
      {sent && link && (
        <p className="px-4 pb-3 text-xs text-muted-foreground">
          Send {sent.email} this link, privately; it works once, until {new Date(sent.expires_at).toLocaleString()}:{" "}
          <code className="break-all text-foreground" data-testid="invite-link">
            {link}
          </code>
        </p>
      )}
    </Section>
  );
}

const DAY = 86_400;

/**
 * Your API tokens (§18.2): bearer tokens for scripts and CI that act as you,
 * narrowed to a project or to reading, until they expire. Shown once.
 */
function ApiTokens() {
  const qc = useQueryClient();
  const tokens = useQuery(apiTokensQuery);
  const projects = useQuery(projectsQuery).data ?? [];
  const [name, setName] = useState("");
  const [days, setDays] = useState(30);
  const [readOnly, setReadOnly] = useState(false);
  const [project, setProject] = useState("");
  const refresh = () => void qc.invalidateQueries({ queryKey: ["api-tokens"] });
  const create = useMutation({
    mutationFn: () =>
      call(
        api.POST("/v1/auth/tokens", {
          body: {
            name: name.trim() || undefined,
            ttl_seconds: days * DAY,
            scopes: readOnly ? ["read"] : undefined,
            projects: project ? [project] : undefined,
          },
        }),
      ),
    onSuccess: () => {
      setName("");
      refresh();
    },
    onError: report("Creating a token"),
  });
  const revoke = useMutation({
    mutationFn: (id: string) => call(api.DELETE("/v1/auth/tokens/{id}", { params: { path: { id } } })),
    onSuccess: (_, id) => {
      if (create.data?.id === id) create.reset();
      refresh();
    },
    onError: report("Revoking"),
  });
  const projectName = (id: string) => projects.find((p) => p.id === id)?.name ?? id;
  const made = create.data?.token;
  return (
    <Section title="API tokens">
      {tokens.isPending ? (
        <div className="px-4 pb-4">
          <Rows n={2} />
        </div>
      ) : tokens.isError ? (
        <p className="px-4 pb-4 text-muted-foreground">{errorMessage(tokens.error)}</p>
      ) : (
        <ul className="divide-y">
          {tokens.data.map((t) => (
            <li key={t.id} className="flex items-center gap-4 px-4 py-2" data-testid={`token-${t.name}`}>
              <div className="flex-1">
                <div className="font-medium">
                  {t.name} <code className="ml-1 text-xs text-muted-foreground">{t.prefix}…</code>
                </div>
                <div className="text-xs text-muted-foreground">
                  {t.scopes.length ? t.scopes.join(", ") : "every operation"}
                  {t.projects ? ` · ${t.projects.map(projectName).join(", ")}` : " · all your projects"} · expires{" "}
                  {new Date(t.expires_at).toLocaleDateString()} ·{" "}
                  {t.last_used_at ? `used ${ago(t.last_used_at)}` : "never used"}
                </div>
              </div>
              <Button size="xs" variant="destructive-outline" onClick={() => revoke.mutate(t.id)}>
                Revoke
              </Button>
            </li>
          ))}
          {tokens.data.length === 0 && <li className="px-4 py-2 text-muted-foreground">No API tokens.</li>}
        </ul>
      )}
      <form
        className="flex flex-wrap items-center gap-2 px-4 py-3"
        onSubmit={(e) => {
          e.preventDefault();
          create.mutate();
        }}
      >
        <input
          aria-label="Token name"
          placeholder="ci"
          value={name}
          onChange={(e) => setName(e.target.value)}
          className="w-40 rounded-md border bg-background px-2 py-1"
        />
        <select
          aria-label="Expires in"
          value={days}
          onChange={(e) => setDays(Number(e.target.value))}
          className="rounded-md border bg-background px-2 py-1"
        >
          {[7, 30, 90].map((d) => (
            <option key={d} value={d}>
              {d} days
            </option>
          ))}
        </select>
        <select
          aria-label="Token project"
          value={project}
          onChange={(e) => setProject(e.target.value)}
          className="rounded-md border bg-background px-2 py-1"
        >
          <option value="">All projects</option>
          {projects.map((p) => (
            <option key={p.id} value={p.id}>
              {p.name}
            </option>
          ))}
        </select>
        <label className="flex items-center gap-1 text-xs">
          <input type="checkbox" checked={readOnly} onChange={(e) => setReadOnly(e.target.checked)} /> Read-only
        </label>
        <Button variant="outline" type="submit" size="xs" disabled={create.isPending}>
          Create token
        </Button>
      </form>
      {made && (
        <div className="space-y-1 px-4 pb-3 text-xs text-muted-foreground">
          <p>Copy it now: it won't be shown again. Send it as an Authorization: Bearer header.</p>
          <div className="flex items-center gap-2">
            <code className="break-all text-foreground" data-testid="new-token">
              {made}
            </code>
            <Button size="xs" variant="ghost" onClick={() => void navigator.clipboard?.writeText(made)}>
              Copy
            </Button>
          </div>
        </div>
      )}
    </Section>
  );
}

/** Your signed-in browsers. */
function Sessions() {
  const sessions = useQuery(sessionsQuery);
  const qc = useQueryClient();
  const revoke = useMutation({
    mutationFn: (id: string) => call(api.DELETE("/v1/auth/sessions/{id}", { params: { path: { id } } })),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ["sessions"] }),
    onError: (e) => notify(`Signing out: ${e.message}`),
  });
  const by = {
    device_code: "a device's code",
    passkey: "a passkey",
    oidc: "OIDC",
    cloudflare_access: "Cloudflare Access",
  } as Record<string, string>;
  return (
    <Section title="Sessions">
      {sessions.isPending ? (
        <div className="px-4 pb-4">
          <Rows />
        </div>
      ) : sessions.isError ? (
        <p className="px-4 pb-4 text-muted-foreground">{errorMessage(sessions.error)}</p>
      ) : (
        <ul className="divide-y">
          {sessions.data.map((s) => (
            <li key={s.id} className="flex items-center gap-4 px-4 py-2">
              <div className="flex-1">
                <div className="font-medium">
                  {s.name}
                  {s.current && <span className="ml-2 text-xs text-primary">this browser</span>}
                </div>
                <div className="text-xs text-muted-foreground">
                  signed in {ago(s.created_at)} with {by[s.auth_method] ?? s.auth_method} · last seen {ago(s.last_seen_at)}
                </div>
              </div>
              {!s.current && (
                <Button variant="outline" size="xs" onClick={() => revoke.mutate(s.id)}>
                  Sign out
                </Button>
              )}
            </li>
          ))}
        </ul>
      )}
    </Section>
  );
}
