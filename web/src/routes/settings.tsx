import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, Outlet, useLocation, useNavigate } from "@tanstack/react-router";
import {
  Archive,
  ArchiveX,
  Bell,
  Bot,
  Building2,
  ChartColumn,
  FileDiff,
  GitBranch,
  SquareKanban,
  Info,
  Keyboard,
  KeyRound,
  Laptop,
  ListChecks,
  LockKeyhole,
  MonitorSmartphone,
  Palette,
  Plug,
  Plus,
  SlidersHorizontal,
  Smartphone,
  SquarePen,
  Tablet,
  Trash2,
  UserRound,
  Users,
} from "lucide-react";
import { type ComponentType, useState } from "react";
import { useShallow } from "zustand/react/shallow";
import { AccountChangedError, api, call, errorMessage } from "@/api/client";
import {
  apiKeysQuery,
  devicesQuery,
  projectsQuery,
  threadsQuery,
} from "@/api/queries";
import type { Project, Thread } from "@/api/types";
import { Confirm } from "@/components/confirm";
import { DeleteThreadDialog } from "@/components/delete-thread";
import { GithubAccount } from "@/components/github-account";
import { notify } from "@/components/notices";
import { Choice, CodeBox, CopyButton, PageBody, PageHeader } from "@/components/page";
import { Field, SettingsEmpty, SettingsLoading, SettingsRow, SettingsSection } from "@/components/settings-layout";
import { SettingsSearch } from "@/components/settings-search";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Dialog, DialogFooter, DialogHeader, DialogPanel, DialogPopup, DialogTitle, DialogDescription } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Switch } from "@/components/ui/switch";
import { Select, SelectGroup, SelectGroupLabel, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Tooltip, TooltipPopup, TooltipTrigger } from "@/components/ui/tooltip";
import { ConnectPhone } from "@/components/connect-phone";
import { deviceSummary } from "@/lib/device";
import { useCompact } from "@/lib/compact";
import type { SendKey } from "@/lib/composer";
import { DICTATION_LANGUAGES, speechRecognition, useVoice } from "@/lib/dictation";
import type { TimestampFormat } from "@/lib/format";
import type { ToolCallVisibility } from "@/lib/turns";
import { ago } from "@/lib/format";
import { useCurrent, useOnePassword } from "@/lib/org";
import { apiKeySecret, newDeviceKey } from "@/lib/phone-link";
import { MAX_TERMINAL_FONT_SIZE, MIN_TERMINAL_FONT_SIZE, useUi } from "@/lib/store";
import { AUTO_SETTLE_DAYS, MAX_AUTO_SETTLE_DAYS, MIN_AUTO_SETTLE_DAYS } from "@/lib/thread-list";
import type { SettingsPath } from "@/lib/settings-search";
import { cn } from "@/lib/utils";

/** A failure worth a notice. */
export const report = (what: string) => (e: Error) => {
  if (!(e instanceof AccountChangedError)) notify(`${what}: ${e.message}`);
};

type Page = {
  to: SettingsPath;
  title: string;
  icon: ComponentType<{ className?: string }>;
};

const personal: Page[] = [
  { to: "/settings", title: "Account", icon: UserRound },
  { to: "/settings/devices", title: "Devices", icon: MonitorSmartphone },
  { to: "/settings/keys", title: "API keys", icon: KeyRound },
  { to: "/settings/appearance", title: "Appearance", icon: Palette },
  { to: "/settings/interface", title: "Interface", icon: SlidersHorizontal },
  { to: "/settings/notifications", title: "Notifications", icon: Bell },
  { to: "/settings/assistant", title: "Assistant", icon: Bot },
  { to: "/settings/defaults", title: "Defaults", icon: SquarePen },
  { to: "/settings/keybindings", title: "Keybindings", icon: Keyboard },
  { to: "/settings/diff", title: "Diff", icon: FileDiff },
  { to: "/settings/threads", title: "Threads", icon: ListChecks },
  { to: "/settings/archived", title: "Archived threads", icon: Archive },
  { to: "/settings/usage", title: "Usage", icon: ChartColumn },
  { to: "/settings/about", title: "About", icon: Info },
];

const organization: Page[] = [
  { to: "/settings/org", title: "General", icon: Building2 },
  { to: "/settings/members", title: "Members", icon: Users },
  { to: "/settings/github", title: "GitHub", icon: GitBranch },
  { to: "/settings/linear", title: "Linear", icon: SquareKanban },
  { to: "/settings/inference", title: "Inference", icon: Bot },
  { to: "/settings/mcp", title: "Connectors", icon: Plug },
  { to: "/settings/secrets", title: "Secrets", icon: LockKeyhole },
];

/** The org's pages, without Secrets while 1Password is off. */
function useOrganizationPages(): Page[] {
  const onePassword = useOnePassword();
  return onePassword ? organization : organization.filter((page) => page.to !== "/settings/secrets");
}

/** Settings, in T3 Code's layout: sections on the left, the section on the right. */
export function SettingsLayout() {
  const { org } = useCurrent();
  const orgPages = useOrganizationPages();
  return (
    <div className="flex min-h-0 flex-1">
      <nav aria-label="Settings sections" className="hidden w-56 shrink-0 flex-col border-e md:flex">
        <div className="flex h-(--workspace-topbar-height) shrink-0 items-center border-b px-4 max-md:hidden">
          <h1 className="text-sm font-semibold">Settings</h1>
        </div>
        <div className="overflow-y-auto p-2">
          <SettingsSearch>
            <div className="flex flex-col gap-4">
              <NavGroup heading="User" pages={personal} />
              <NavGroup heading="Organization" detail={org?.name} pages={orgPages} />
            </div>
          </SettingsSearch>
        </div>
      </nav>
      <div className="flex min-h-0 min-w-0 flex-1 flex-col md:min-w-md">
        <Outlet />
      </div>
    </div>
  );
}

function NavGroup({ heading, detail, pages }: { heading: string; detail?: string; pages: Page[] }) {
  return (
    <div className="flex flex-col gap-0.5">
      <h2 className="truncate px-2 pb-1 text-xs font-medium text-muted-foreground/80 max-md:sr-only">
        {heading}
        {detail && <span className="font-normal text-muted-foreground/60"> · {detail}</span>}
      </h2>
      {pages.map(({ to, title, icon: Icon }) => (
        <Link
          key={to}
          to={to}
          activeOptions={{ exact: true }}
          className="flex h-8 items-center gap-2.5 rounded-(--control-radius) px-2.5 text-sm text-muted-foreground outline-none hover:bg-sidebar-row-hover hover:text-foreground focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
          activeProps={{ className: "bg-accent text-foreground font-medium", "aria-current": "page" }}
        >
          <Icon className="size-4 shrink-0" />
          <span className="truncate max-md:sr-only">{title}</span>
        </Link>
      ))}
    </div>
  );
}

/** A settings page: its title in the top bar, its sections below. */
export function SettingsPage({ title, children }: { title: string; children: React.ReactNode }) {
  const compact = useCompact();
  const { org } = useCurrent();
  const path = useLocation({ select: (location) => location.pathname.replace(/\/$/, "") });
  const orgPage = organization.some((page) => page.to === path);
  const scope = orgPage ? (org ? `Organization · ${org.name}` : "Organization") : "User";
  return (
    <>
      <PageHeader title={compact ? <MobileSettingsSection /> : title} titleLabel={title} context={scope} />
      <PageBody>{children}</PageBody>
    </>
  );
}

/** All settings remain named and reachable without a narrow icon rail. */
function MobileSettingsSection() {
  const path = useLocation({ select: (location) => location.pathname.replace(/\/$/, "") });
  const navigate = useNavigate();
  const { org } = useCurrent();
  const orgPages = useOrganizationPages();
  const pages = [...personal, ...organization];
  const groups: [string, Page[]][] = [
    ["User", personal],
    [org ? `Organization · ${org.name}` : "Organization", orgPages],
  ];
  return (
    <Select
      value={path}
      items={pages.map((page) => ({ value: page.to, label: page.title }))}
      onValueChange={(to) => to && void navigate({ to })}
    >
      <SelectTrigger aria-label="Settings section" variant="ghost" className="max-w-full min-w-0 px-2 font-semibold text-foreground">
        <SelectValue />
      </SelectTrigger>
      <SelectPopup alignItemWithTrigger={false}>
        {groups.map(([label, list]) => (
          <SelectGroup key={label}>
            <SelectGroupLabel>{label}</SelectGroupLabel>
            {list.map((page) => <SelectItem key={page.to} value={page.to}>{page.title}</SelectItem>)}
          </SelectGroup>
        ))}
      </SelectPopup>
    </Select>
  );
}

/** Settings → Account (§19.1): your GitHub account. */
export function AccountSettings() {
  return (
    <SettingsPage title="Account">
      <GithubAccount />
    </SettingsPage>
  );
}

/** Settings → Devices (§18.3): approving a device, and your devices. */
export function DeviceSettings() {
  return (
    <SettingsPage title="Devices">
      <Approve />
      <Devices />
    </SettingsPage>
  );
}

/** Settings → API keys (§18.4). */
export function KeySettings() {
  return (
    <SettingsPage title="API keys">
      <ApiKeys />
    </SettingsPage>
  );
}

const TERMINAL_FONT_SIZES = Array.from({ length: MAX_TERMINAL_FONT_SIZE - MIN_TERMINAL_FONT_SIZE + 1 }, (_, i) => MIN_TERMINAL_FONT_SIZE + i);

/** Settings → Interface: how this browser shows things, kept in it. */
export function InterfaceSettings() {
  const collapsed = useUi((s) => !!s.diffPrefs.collapsed);
  const terminalFontSize = useUi((s) => s.terminalFontSize);
  const followUp = useUi((s) => s.followUp);
  const sendKey = useUi((s) => s.sendKey);
  const voiceLang = useVoice((s) => s.lang);
  const { timestampFormat, chatWidth, toolCalls, wordWrap, math } = useUi(
    useShallow((s) => ({ timestampFormat: s.timestampFormat, chatWidth: s.chatWidth, toolCalls: s.toolCalls, wordWrap: s.wordWrap, math: s.math })),
  );
  const mod = /Mac|iPhone|iPad/.test(navigator.platform) ? "⌘" : "Ctrl";
  return (
    <SettingsPage title="Interface">
      <SettingsSection title="Chat">
        <SettingsRow
          title="Timestamp format"
          description="How times in the chat read: as your system has them, or on a 12 or 24 hour clock."
          control={
            <Choice
              label="Timestamp format"
              value={timestampFormat}
              options={[
                ["locale", "System default"],
                ["12-hour", "12-hour"],
                ["24-hour", "24-hour"],
              ]}
              onChange={(v) => useUi.getState().setTimestampFormat(v as TimestampFormat)}
            />
          }
        />
        <SettingsRow
          title="Chat width"
          description="How wide the conversation and the composer run."
          control={
            <Choice
              label="Chat width"
              value={chatWidth}
              options={[
                ["comfortable", "Comfortable"],
                ["wide", "Wide"],
                ["full", "Full"],
              ]}
              onChange={(v) => useUi.getState().setChatWidth(v as "comfortable" | "wide" | "full")}
            />
          }
        />
        <SettingsRow
          title="Tool calls in chat"
          description="Hide the commands and calls the agent runs. Hide successful keeps failures. Zen shows only final answers. Approvals, questions, and errors always show."
          control={
            <Choice
              label="Tool calls in chat"
              value={toolCalls}
              options={[
                ["showAll", "Show all"],
                ["hideSuccessful", "Hide successful"],
                ["hideAll", "Hide all"],
                ["zen", "Zen"],
              ]}
              onChange={(v) => useUi.getState().setToolCalls(v as ToolCallVisibility)}
            />
          }
        />
        <SettingsRow
          title="Wrap code lines"
          description="Code blocks in answers start with their long lines wrapped. Each block can still switch."
          control={<Switch aria-label="Wrap code lines" checked={wordWrap} onCheckedChange={(on) => useUi.getState().setWordWrap(on)} />}
        />
        <SettingsRow
          title="Render math"
          description="Typeset $…$ and $$…$$ in answers as math. Off, they show as written."
          control={<Switch aria-label="Render math" checked={math} onCheckedChange={(on) => useUi.getState().setMath(on)} />}
        />
      </SettingsSection>
      <SettingsSection title="Composer">
        <SettingsRow
          title="Send shortcut"
          description={`What sends a message. Shift + Enter always adds a new line; ${mod} + ${mod === "⌘" ? "⌥" : "Alt"} + Enter sends and starts a new thread.`}
          control={
            <Choice
              label="Send shortcut"
              value={sendKey}
              options={[
                ["enter", "Enter"],
                ["mod-enter-multiline", `${mod} + Enter when multiline`],
                ["mod-enter", `${mod} + Enter`],
              ]}
              onChange={(v) => useUi.getState().setSendKey(v as SendKey)}
            />
          }
        />
      </SettingsSection>
      <SettingsSection title="Voice">
        <SettingsRow
          title="Dictation language"
          description={
            speechRecognition()
              ? `What the composer's dictation (the mic, or ${mod} + Shift + D) listens for. The browser does the recognizing.`
              : "This browser can't recognize speech, so the composer has no dictation here."
          }
          control={
            <Choice
              label="Dictation language"
              value={voiceLang || "auto"}
              options={DICTATION_LANGUAGES.map(([v, l]) => [v || "auto", l] as const)}
              onChange={(v) => useVoice.getState().setLang(v === "auto" ? "" : v)}
            />
          }
        />
      </SettingsSection>
      <SettingsSection title="Follow-ups">
        <SettingsRow
          title="Follow-up behavior"
          description={`Queue follow-ups while the agent runs or steer the current run. Press ${mod} + Enter to do the opposite for one message.`}
          control={
            <Choice
              label="Follow-up behavior"
              value={followUp}
              options={[
                ["steer", "Steer"],
                ["queue", "Queue"],
              ]}
              onChange={(v) => useUi.getState().setFollowUp(v as "steer" | "queue")}
            />
          }
        />
      </SettingsSection>
      <SettingsSection title="Diffs">
        <SettingsRow
          title="Default diff file state"
          description="Start with files expanded or collapsed when opening diffs."
          control={
            <Choice
              label="Default diff file state"
              value={collapsed ? "collapsed" : "expanded"}
              options={[
                ["expanded", "Expanded"],
                ["collapsed", "Collapsed"],
              ]}
              onChange={(v) => useUi.getState().setDiffPrefs({ collapsed: v === "collapsed" })}
            />
          }
        />
      </SettingsSection>
      <SettingsSection title="Terminal">
        <SettingsRow
          title="Terminal font size"
          description="The size of the text in terminals."
          control={
            <Choice
              label="Terminal font size"
              value={String(terminalFontSize)}
              options={TERMINAL_FONT_SIZES.map((px) => [String(px), `${px} px`] as const)}
              onChange={(v) => useUi.getState().setTerminalFontSize(Number(v))}
            />
          }
        />
      </SettingsSection>
    </SettingsPage>
  );
}

/** Settings → Threads: when idle threads settle on their own (T3 Code's auto-settle), kept in this browser. */
export function ThreadSettings() {
  const days = useUi((s) => s.autoSettleDays);
  const set = useUi((s) => s.setAutoSettleDays);
  const [typed, setTyped] = useState<string | null>(null);
  const commit = () => {
    const n = Math.round(Number(typed));
    if (typed !== null && typed.trim() && Number.isFinite(n)) set(Math.min(MAX_AUTO_SETTLE_DAYS, Math.max(MIN_AUTO_SETTLE_DAYS, n)));
    setTyped(null);
  };
  return (
    <SettingsPage title="Threads">
      <SettingsSection title="Auto-settle">
        <SettingsRow
          title="Auto-settle inactive threads"
          description="Sidebar threads with no activity for this long settle automatically. Pinned threads, and threads set to never auto-settle, stay."
          control={
            <Switch aria-label="Auto-settle inactive threads" checked={days !== null} onCheckedChange={(on) => set(on ? AUTO_SETTLE_DAYS : null)} />
          }
        />
        {days !== null && (
          <SettingsRow
            title="Days before auto-settle"
            description="Any new activity un-settles a thread automatically."
            control={
              <Input
                aria-label="Days before auto-settle"
                type="number"
                min={MIN_AUTO_SETTLE_DAYS}
                max={MAX_AUTO_SETTLE_DAYS}
                className="w-20"
                value={typed ?? String(days)}
                onChange={(e) => setTyped(e.target.value)}
                onBlur={commit}
                onKeyDown={(e) => e.key === "Enter" && commit()}
              />
            }
          />
        )}
      </SettingsSection>
    </SettingsPage>
  );
}

/** Settings → Archived threads (T3 Code's ArchivedThreadsPanel): each project's, to unarchive or delete. */
export function ArchivedThreadSettings() {
  const { projects: regular, oneOffProject } = useCurrent();
  const projects = [...(oneOffProject ? [oneOffProject] : []), ...regular];
  return (
    <SettingsPage title="Archived threads">
      {projects.length === 0 ? (
        <SettingsSection title="Archive">
          <SettingsEmpty>No archived threads.</SettingsEmpty>
        </SettingsSection>
      ) : (
        projects.map((p) => <ArchivedThreads key={p.id} project={p} />)
      )}
    </SettingsPage>
  );
}

function ArchivedThreads({ project }: { project: Project }) {
  const qc = useQueryClient();
  const archived = useQuery({
    queryKey: ["threads", { project: project.id, archived: true }],
    queryFn: () => call(api.GET("/v1/threads", { params: { query: { project: project.id, archived_only: true } } })),
  });
  const [deleting, setDeleting] = useState<Thread | null>(null);
  const [deleteOpen, setDeleteOpen] = useState(false);
  const unarchive = useMutation({
    mutationFn: (t: Thread) => call(api.POST("/v1/threads/{id}/unarchive", { params: { path: { id: t.id } } })),
    onSuccess: (d) => {
      qc.setQueryData(["thread", d.thread.id], d);
      void qc.invalidateQueries({ queryKey: ["threads"] });
      void qc.invalidateQueries({ queryKey: threadsQuery(project.id).queryKey });
    },
    onError: report("Failed to unarchive the thread"),
  });
  const list = [...(archived.data ?? [])].sort((a, b) => (b.archived_at ?? b.created_at).localeCompare(a.archived_at ?? a.created_at));
  return (
    <SettingsSection title={project.display_name}>
      {archived.isPending ? (
        <SettingsLoading rows={1} />
      ) : archived.isError ? (
        <SettingsEmpty>{errorMessage(archived.error)}</SettingsEmpty>
      ) : list.length === 0 ? (
        <SettingsEmpty>No archived threads.</SettingsEmpty>
      ) : (
        list.map((t) => (
          <SettingsRow
            key={t.id}
            title={t.title || "Untitled"}
            description={`Archived ${ago(t.archived_at ?? t.created_at)} · Created ${ago(t.created_at)}`}
            control={
              <div className="flex shrink-0 items-center gap-2">
                <Tooltip>
                  <TooltipTrigger
                    render={
                      <Button
                        variant="outline"
                        size="icon-sm"
                        aria-label={`Unarchive ${t.title || "Untitled"}`}
                        disabled={unarchive.isPending && unarchive.variables?.id === t.id}
                        onClick={() => unarchive.mutate(t)}
                      />
                    }
                  >
                    <ArchiveX className="size-3.5" />
                  </TooltipTrigger>
                  <TooltipPopup>Unarchive</TooltipPopup>
                </Tooltip>
                <Tooltip>
                  <TooltipTrigger
                    render={
                      <Button
                        variant="destructive-outline"
                        size="icon-sm"
                        aria-label={`Delete ${t.title || "Untitled"}`}
                        onClick={() => {
                          setDeleting(t);
                          setDeleteOpen(true);
                        }}
                      />
                    }
                  >
                    <Trash2 className="size-3.5" />
                  </TooltipTrigger>
                  <TooltipPopup>Delete</TooltipPopup>
                </Tooltip>
              </div>
            }
          />
        ))
      )}
      {deleting && <DeleteThreadDialog thread={deleting} open={deleteOpen} onOpenChange={setDeleteOpen} />}
    </SettingsSection>
  );
}

/** A device's join string (`anastroctl login` prints it), or its bare endpoint ID: the key, and the name it suggests. */
export function parseJoin(input: string): { endpointId: string; name?: string } | undefined {
  const text = input.trim();
  const rest = text.startsWith("anastro-device:") ? text.slice("anastro-device:".length) : text;
  const [id, query = ""] = rest.split("?", 2);
  if (!/^[0-9a-f]{64}$/i.test(id)) return undefined;
  let name: string | undefined;
  try {
    name = new URLSearchParams(query).get("name")?.trim() || undefined;
  } catch {
    name = undefined;
  }
  return { endpointId: id.toLowerCase(), name };
}

/** Approve a new device by its key: a sensitive action (§18.3). */
function Approve() {
  const [join, setJoin] = useState("");
  const [done, setDone] = useState<string>();
  const device = parseJoin(join);
  const approveDevice = useMutation({
    mutationFn: () =>
      call(
        api.POST("/v1/auth/devices", {
          body: { endpoint_id: device?.endpointId ?? "", name: device?.name ?? "device", pairing: false },
        }),
      ).then((d) => `device ${d.device.name}`),
    onSuccess: (what) => {
      setDone(`Approved ${what}.`);
      setJoin("");
    },
    onError: report("Approving"),
  });
  return (
    <SettingsSection title="Approve a device">
      <SettingsRow
        title="Device"
        description="The line anastroctl login prints (anastro-device:…), or a device's endpoint ID. Its key becomes one of your devices."
        status={done && <span className="text-success-foreground">{done}</span>}
        control={
          <form className="flex flex-wrap items-center gap-2" onSubmit={(e) => e.preventDefault()}>
            <Input
              aria-label="Device"
              placeholder="anastro-device:…"
              size="sm"
              font="mono"
              className="w-72"
              value={join}
              onChange={(e) => {
                setDone(undefined);
                setJoin(e.target.value);
              }}
            />
            <Button variant="outline" size="sm" disabled={!device || approveDevice.isPending} onClick={() => approveDevice.mutate()}>
              Approve device
            </Button>
          </form>
        }
      />
    </SettingsSection>
  );
}

const kindIcons = { computer: Laptop, phone: Smartphone, tablet: Tablet };

/** Your devices: CLIs, `anastroctl ui` and the apps, each its own key (§18.3). */
function Devices() {
  const qc = useQueryClient();
  const devices = useQuery(devicesQuery);
  const revoke = useMutation({
    mutationFn: (endpoint_id: string) => call(api.DELETE("/v1/auth/devices/{endpoint_id}", { params: { path: { endpoint_id } } })),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ["devices"] }),
    onError: report("Revoking"),
  });
  const list = (devices.data ?? []).filter((d) => !d.revoked_at);
  return (
    <SettingsSection
      title="Devices"
      icon={<Laptop className="size-4 text-muted-foreground" />}
      description="Computers and phones you've approved to act as you: anastroctl, the desktop app, the phone app."
      headerAction={<ConnectPhone />}
    >
      {devices.isPending ? (
        <SettingsLoading />
      ) : devices.isError ? (
        <SettingsEmpty>{errorMessage(devices.error)}</SettingsEmpty>
      ) : list.length === 0 ? (
        <SettingsEmpty>No devices.</SettingsEmpty>
      ) : (
        list.map((d) => {
          const Icon = (d.info?.kind && kindIcons[d.info.kind]) || MonitorSmartphone;
          const summary = deviceSummary(d.info);
          const details = [d.info?.model, d.info?.arch, d.info?.client].filter(Boolean).join(" · ");
          return (
            <SettingsRow
              key={d.endpoint_id}
              data-testid={`device-${d.name}`}
              title={
                <>
                  <Icon className="size-4 shrink-0 text-muted-foreground" aria-label={d.info?.kind ?? "device"} />
                  {d.name}
                  {d.current && <Badge variant="info">this device</Badge>}
                </>
              }
              description={
                <>
                  {summary && (
                    <span className="block text-foreground/80" title={details || undefined}>
                      {summary}
                    </span>
                  )}
                  <code className="font-mono">{d.endpoint_id.slice(0, 12)}…</code> · approved {ago(d.approved_at)}
                  {d.expires_at && ` · expires ${new Date(d.expires_at).toLocaleDateString()}`}
                </>
              }
              control={
                <Confirm
                  title={`Revoke ${d.name}?`}
                  description="It's signed out at once, and needs approving again to come back."
                  action="Revoke"
                  onConfirm={() => revoke.mutate(d.endpoint_id)}
                  trigger={
                    <Button size="xs" variant="destructive-outline">
                      Revoke
                    </Button>
                  }
                />
              }
            />
          );
        })
      )}
    </SettingsSection>
  );
}

const DAY = 86_400;

/**
 * Your API keys (§18.4): key pairs for scripts and CI that act as you,
 * narrowed to a project or to reading, until they expire. This browser makes
 * the key pair and registers only its public half; the secret is shown once.
 */
function ApiKeys() {
  const qc = useQueryClient();
  const keys = useQuery(apiKeysQuery);
  const projects = useQuery(projectsQuery).data ?? [];
  const [made, setMade] = useState<{ id: string; secret: string }>();
  const revoke = useMutation({
    mutationFn: (id: string) => call(api.DELETE("/v1/auth/keys/{id}", { params: { path: { id } } })),
    onSuccess: (_, id) => {
      if (made?.id === id) setMade(undefined);
      void qc.invalidateQueries({ queryKey: ["api-keys"] });
    },
    onError: report("Revoking"),
  });
  const projectName = (id: string) => projects.find((p) => p.id === id)?.name ?? id;
  return (
    <SettingsSection
      title="API keys"
      icon={<KeyRound className="size-4 text-muted-foreground" />}
      description="Keys for scripts and CI. They act as you, narrowed to what you choose, until they expire."
      headerAction={<CreateKey onMade={setMade} />}
    >
      {made && (
        <SettingsRow
          title="Your new key"
          description="Copy it now: it won't be shown again, and the cluster never had it. Give it to anastroctl as ANASTRO_KEY."
          className="bg-success/4"
        >
          <div className="mt-2 flex items-center gap-2">
            <CodeBox data-testid="new-key" className="flex-1">
              {made.secret}
            </CodeBox>
            <CopyButton text={made.secret} />
          </div>
        </SettingsRow>
      )}
      {keys.isPending ? (
        <SettingsLoading />
      ) : keys.isError ? (
        <SettingsEmpty>{errorMessage(keys.error)}</SettingsEmpty>
      ) : keys.data.length === 0 ? (
        <SettingsEmpty>No API keys.</SettingsEmpty>
      ) : (
        keys.data.map((k) => (
          <SettingsRow
            key={k.id}
            data-testid={`key-${k.name}`}
            title={
              <>
                {k.name}
                <code className="text-xs font-normal text-muted-foreground">{k.endpoint_id.slice(0, 10)}…</code>
              </>
            }
            description={
              <>
                {k.scopes.length ? k.scopes.join(", ") : "every operation"}
                {k.projects ? ` · ${k.projects.map(projectName).join(", ")}` : " · all your projects"} · expires{" "}
                {new Date(k.expires_at).toLocaleDateString()} · {k.last_used_at ? `used ${ago(k.last_used_at)}` : "never used"}
              </>
            }
            control={
              <Confirm
                title={`Revoke ${k.name}?`}
                description="Anything using it stops working at once."
                action="Revoke"
                onConfirm={() => revoke.mutate(k.id)}
                trigger={
                  <Button size="xs" variant="destructive-outline">
                    Revoke
                  </Button>
                }
              />
            }
          />
        ))
      )}
    </SettingsSection>
  );
}

function CreateKey({ onMade }: { onMade(k: { id: string; secret: string }): void }) {
  const qc = useQueryClient();
  const projects = useQuery(projectsQuery).data ?? [];
  const [open, setOpen] = useState(false);
  const [name, setName] = useState("");
  const [days, setDays] = useState("30");
  const [readOnly, setReadOnly] = useState(false);
  const [project, setProject] = useState("*");
  const create = useMutation({
    mutationFn: async () => {
      const { seed, endpointId } = await newDeviceKey();
      const k = await call(
        api.POST("/v1/auth/keys", {
          body: {
            name: name.trim() || undefined,
            endpoint_id: endpointId,
            ttl_seconds: Number(days) * DAY,
            scopes: readOnly ? ["read"] : undefined,
            projects: project !== "*" ? [project] : undefined,
          },
        }),
      );
      return { id: k.id, secret: apiKeySecret(seed) };
    },
    onSuccess: (k) => {
      onMade(k);
      setOpen(false);
      setName("");
      void qc.invalidateQueries({ queryKey: ["api-keys"] });
    },
    onError: report("Creating a key"),
  });
  return (
    <>
      <Button size="xs" onClick={() => setOpen(true)}>
        <Plus /> New key
      </Button>
      <Dialog open={open} onOpenChange={setOpen}>
        <DialogPopup className="max-w-md">
          <form
            className="flex min-h-0 flex-col"
            onSubmit={(e) => {
              e.preventDefault();
              create.mutate();
            }}
          >
            <DialogHeader>
              <DialogTitle>New API key</DialogTitle>
              <DialogDescription>It acts as you. You'll see it once.</DialogDescription>
            </DialogHeader>
            <DialogPanel>
              <Field label="Name">
                <Input aria-label="Key name" placeholder="ci" value={name} onChange={(e) => setName(e.target.value)} />
              </Field>
              <div className="grid grid-cols-2 gap-3">
                <Field label="Expires in">
                  <Choice
                    label="Expires in"
                    className="w-full"
                    value={days}
                    onChange={setDays}
                    options={[
                      ["7", "7 days"],
                      ["30", "30 days"],
                      ["90", "90 days"],
                    ]}
                  />
                </Field>
                <Field label="Project">
                  <Choice
                    label="Key project"
                    className="w-full"
                    value={project}
                    onChange={setProject}
                    options={[["*", "All projects"], ...projects.map((p) => [p.id, p.display_name] as const)]}
                  />
                </Field>
              </div>
              <label className={cn("flex items-center justify-between gap-4 rounded-lg border px-3 py-2.5")}>
                <span>
                  <span className="block text-sm font-medium">Read-only</span>
                  <span className="block text-xs text-muted-foreground">Only GET requests; no terminals.</span>
                </span>
                <Switch aria-label="Read-only" checked={readOnly} onCheckedChange={setReadOnly} />
              </label>
            </DialogPanel>
            <DialogFooter variant="bare">
              <Button variant="ghost" onClick={() => setOpen(false)}>
                Cancel
              </Button>
              <Button type="submit" disabled={create.isPending}>
                Create key
              </Button>
            </DialogFooter>
          </form>
        </DialogPopup>
      </Dialog>
    </>
  );
}
