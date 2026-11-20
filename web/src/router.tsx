import { MutationCache, QueryCache, QueryClient, useQuery } from "@tanstack/react-query";
import {
  type RouterHistory,
  createRootRouteWithContext,
  createRoute,
  createRouter,
  Outlet,
  redirect,
  useNavigate,
  useRouter,
} from "@tanstack/react-router";
import { AccountChangedError, ApiError } from "./api/client";
import { projectsQuery, whoamiQuery } from "./api/queries";
import { Shell } from "./components/shell";
import { StandaloneHeader, StandalonePage } from "./components/standalone";
import { Rows } from "./components/ui/skeleton";
import { Home, NewThread, NewThreadLink, OneOffThread } from "./routes/home";
import { Machines, type MachinesSearch } from "./routes/machines";
import { Fleet } from "./routes/ops";
import { GithubSettings, type GithubSearch } from "./routes/github";
import { InferenceSettings } from "./routes/inference";
import { McpSettings, type McpSearch } from "./routes/mcp";
import { MemberSettings } from "./routes/members";
import { OrgSettings } from "./routes/org";
import { ProjectSettings } from "./routes/project-settings";
import {
  AccountSettings,
  ArchivedThreadSettings,
  DeviceSettings,
  InterfaceSettings,
  SettingsLayout,
  ThreadSettings,
  KeySettings,
} from "./routes/settings";
import { AboutSettings, AppearanceSettings, DefaultsSettings, DiffSettings, KeybindingSettings, NotificationSettings } from "./routes/preferences";
import { LinearSettings } from "./routes/linear";
import { SecretSettings } from "./routes/secrets";
import { SignIn } from "./routes/sign-in";
import { UsageSettings } from "./routes/usage";
import { Welcome } from "./routes/welcome";
import { ThreadView } from "./routes/thread";
import { AssistantSettings } from "./routes/assistant-settings";
import { AssistantPage } from "./routes/assistant";
import { BoardView } from "./routes/board";
import {
  activateAccountStorage,
  clearSensitiveAccountState,
  clearSensitiveAccountStateForSignIn,
  registerAccountInvalidationHandler,
} from "./lib/account-storage";

type Context = { queryClient: QueryClient };

const rootRoute = createRootRouteWithContext<Context>()({ component: Outlet });

// Signed out: how to open the UI again from a device (§18.2).
const signInRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: "/sign-in",
  component: SignIn,
  beforeLoad: async ({ context }) => {
    const me = await context.queryClient.ensureQueryData(whoamiQuery).catch(() => undefined);
    if (me?.kind === "user") throw redirect({ to: "/" });
    clearSensitiveAccountStateForSignIn();
  },
});

// Everything else needs a signed-in user (§18.2).
const appRoute = createRoute({
  getParentRoute: () => rootRoute,
  id: "app",
  component: Shell,
  beforeLoad: async ({ context }) => {
    const me = await context.queryClient.ensureQueryData(whoamiQuery);
    if (me.kind !== "user") throw redirect({ to: "/sign-in" });
    // Old servers omit cluster_id during a rolling upgrade. Their origin is
    // still a safe temporary boundary; production servers return the
    // immutable configured ID, including through the desktop proxy.
    activateAccountStorage(me.cluster_id?.trim() || window.location.origin, me.id, me.device);
  },
});

const homeRoute = createRoute({ getParentRoute: () => appRoute, path: "/", component: Home });
const welcomeRoute = createRoute({ getParentRoute: () => appRoute, path: "/welcome", component: Welcome });
// A prompt link: a new thread with the prompt in its composer.
const newThreadLinkRoute = createRoute({ getParentRoute: () => appRoute, path: "/new", component: NewThreadLink });
const oneOffRoute = createRoute({ getParentRoute: () => appRoute, path: "/one-off", component: OneOffThread });

function useProject(projectId: string) {
  return useQuery(projectsQuery).data?.find((p) => p.id === projectId);
}

const projectRoute = createRoute({
  getParentRoute: () => appRoute,
  path: "/projects/$projectId",
  component: function ProjectPage() {
    const { projectId } = projectRoute.useParams();
    const project = useProject(projectId);
    return project ? <NewThread project={project} /> : <Loading />;
  },
});

const projectSettingsRoute = createRoute({
  getParentRoute: () => appRoute,
  path: "/projects/$projectId/settings",
  component: function ProjectSettingsPage() {
    const { projectId } = projectSettingsRoute.useParams();
    const project = useProject(projectId);
    return project ? <ProjectSettings key={project.id} project={project} /> : <Loading />;
  },
});

const threadRoute = createRoute({
  getParentRoute: () => appRoute,
  path: "/projects/$projectId/threads/$threadId",
  component: function ThreadPage() {
    const { projectId, threadId } = threadRoute.useParams();
    return <ThreadView key={threadId} projectId={projectId} threadId={threadId} />;
  },
});

const boardRoute = createRoute({
  getParentRoute: () => appRoute,
  path: "/projects/$projectId/boards/$boardId",
  component: function BoardPage() {
    const { projectId, boardId } = boardRoute.useParams();
    return <BoardView key={boardId} projectId={projectId} boardId={boardId} />;
  },
});

const machinesRoute = createRoute({
  getParentRoute: () => appRoute,
  path: "/machines",
  validateSearch: (s: Record<string, unknown>): MachinesSearch => ({
    project: typeof s.project === "string" ? s.project : undefined,
    attached: typeof s.attached === "boolean" ? s.attached : undefined,
    state: typeof s.state === "string" ? (s.state as MachinesSearch["state"]) : undefined,
    creator: s.creator === "thread" || s.creator === "direct" ? s.creator : undefined,
    mine: s.mine === true ? true : undefined,
  }),
  component: function MachinesPage() {
    const search = machinesRoute.useSearch();
    const navigate = useNavigate();
    return <Machines search={search} setSearch={(s) => void navigate({ to: "/machines", search: s })} />;
  },
});

const assistantRoute = createRoute({ getParentRoute: () => appRoute, path: "/assistant", component: AssistantPage });
const fleetRoute = createRoute({ getParentRoute: () => appRoute, path: "/fleet", component: Fleet });
const settingsRoute = createRoute({ getParentRoute: () => appRoute, path: "/settings", component: SettingsLayout });
const settingsPages = [
  createRoute({
    getParentRoute: () => settingsRoute,
    path: "/",
    // GitHub comes back here from linking your account.
    validateSearch: (
      s: Record<string, unknown>,
    ): { code?: string; state?: string; redirect_state?: string; redirect_verifier?: string } => ({
      ...(typeof s.code === "string" && { code: s.code }),
      ...(typeof s.state === "string" && { state: s.state }),
      // An app back from the tunnel's redirect store (§11.5).
      ...(typeof s.redirect_state === "string" && { redirect_state: s.redirect_state }),
      ...(typeof s.redirect_verifier === "string" && { redirect_verifier: s.redirect_verifier }),
    }),
    component: AccountSettings,
  }),
  createRoute({ getParentRoute: () => settingsRoute, path: "/devices", component: DeviceSettings }),
  createRoute({ getParentRoute: () => settingsRoute, path: "/keys", component: KeySettings }),
  createRoute({ getParentRoute: () => settingsRoute, path: "/interface", component: InterfaceSettings }),
  createRoute({ getParentRoute: () => settingsRoute, path: "/threads", component: ThreadSettings }),
  createRoute({ getParentRoute: () => settingsRoute, path: "/archived", component: ArchivedThreadSettings }),
  createRoute({ getParentRoute: () => settingsRoute, path: "/org", component: OrgSettings }),
  createRoute({ getParentRoute: () => settingsRoute, path: "/members", component: MemberSettings }),
  createRoute({ getParentRoute: () => settingsRoute, path: "/inference", component: InferenceSettings }),
  createRoute({ getParentRoute: () => settingsRoute, path: "/appearance", component: AppearanceSettings }),
  createRoute({ getParentRoute: () => settingsRoute, path: "/notifications", component: NotificationSettings }),
  createRoute({ getParentRoute: () => settingsRoute, path: "/assistant", component: AssistantSettings }),
  createRoute({ getParentRoute: () => settingsRoute, path: "/defaults", component: DefaultsSettings }),
  createRoute({ getParentRoute: () => settingsRoute, path: "/keybindings", component: KeybindingSettings }),
  createRoute({ getParentRoute: () => settingsRoute, path: "/diff", component: DiffSettings }),
  createRoute({ getParentRoute: () => settingsRoute, path: "/usage", component: UsageSettings }),
  createRoute({ getParentRoute: () => settingsRoute, path: "/about", component: AboutSettings }),
  createRoute({ getParentRoute: () => settingsRoute, path: "/secrets", component: SecretSettings }),
  createRoute({ getParentRoute: () => settingsRoute, path: "/linear", component: LinearSettings }),
  // Where GitHub sends the browser back to (§19.1): the manifest flow's and
  // an account link's code, or an install's installation.
  createRoute({
    getParentRoute: () => settingsRoute,
    path: "/github",
    validateSearch: (s: Record<string, unknown>): GithubSearch => {
      const str = (v: unknown) => (typeof v === "string" || typeof v === "number" ? String(v) : undefined);
      return { code: str(s.code), state: str(s.state), installation_id: str(s.installation_id), setup_action: str(s.setup_action) };
    },
    component: GithubSettings,
  }),
  // Where an MCP server's authorization comes back to (§19.9), with how it went.
  createRoute({
    getParentRoute: () => settingsRoute,
    path: "/mcp",
    validateSearch: (s: Record<string, unknown>): McpSearch => ({
      mcp_connected: typeof s.mcp_connected === "string" ? s.mcp_connected : undefined,
      mcp_error: typeof s.mcp_error === "string" ? s.mcp_error : undefined,
      // An app back from the tunnel's redirect store (§11.5).
      ...(typeof s.redirect_state === "string" && { redirect_state: s.redirect_state }),
      ...(typeof s.redirect_verifier === "string" && { redirect_verifier: s.redirect_verifier }),
    }),
    component: McpSettings,
  }),
];

function Loading() {
  return (
    <div className="p-4">
      <Rows />
    </div>
  );
}

function Failed({ error }: { error: unknown }) {
  const router = useRouter();
  return (
    <StandalonePage>
      <div className="space-y-4" role="alert">
        <StandaloneHeader title="Couldn't load Anastro" />
        <pre className="text-xs whitespace-pre-wrap break-words text-muted-foreground">{error instanceof Error ? error.message : String(error)}</pre>
        <button type="button" className="min-h-11 text-primary" onClick={() => void router.invalidate()}>
          Try again
        </button>
      </div>
    </StandalonePage>
  );
}

const routeTree = rootRoute.addChildren([
  signInRoute,
  appRoute.addChildren([
    homeRoute,
    welcomeRoute,
    newThreadLinkRoute,
    oneOffRoute,
    projectRoute,
    projectSettingsRoute,
    threadRoute,
    boardRoute,
    machinesRoute,
    assistantRoute,
    fleetRoute,
    settingsRoute.addChildren(settingsPages),
  ]),
]);

/**
 * The query client and router together: a 401 anywhere means the device
 * signed this browser out (§18.2).
 */
export function createApp(history?: RouterHistory) {
  const onError = (e: unknown) => {
    if (e instanceof ApiError && e.status === 401) {
      try {
        clearSensitiveAccountState();
      } catch {
        // Memory invalidation ran before cleanup reported the storage error.
        // Cache and route invalidation below must still fail closed.
      }
      queryClient.clear();
      queryClient.setQueryData(whoamiQuery.queryKey, { kind: "anonymous" });
      void router.navigate({ to: "/sign-in" });
    }
  };
  const queryClient = new QueryClient({
    queryCache: new QueryCache({ onError: (e) => onError(e) }),
    mutationCache: new MutationCache({ onError: (e) => onError(e) }),
    defaultOptions: {
      queries: { retry: (n, e) => !(e instanceof AccountChangedError) && !(e instanceof ApiError && e.status < 500) && n < 2 },
    },
  });
  const router = createRouter({
    routeTree,
    history,
    context: { queryClient },
    defaultPreload: "intent",
    defaultPendingComponent: Loading,
    defaultErrorComponent: Failed,
  });
  const mutationObservers = new Set<{ reset(): void }>();
  const stopTrackingMutations = queryClient.getMutationCache().subscribe((event) => {
    if (event.type === "observerAdded") mutationObservers.add(event.observer);
    else if (event.type === "observerRemoved") mutationObservers.delete(event.observer);
  });
  const resetInvalidAccount = () => {
    for (const mutation of queryClient.getMutationCache().getAll()) {
      mutation.setOptions({ ...mutation.options, onSuccess: undefined, onError: undefined, onSettled: undefined });
    }
    for (const observer of mutationObservers) observer.reset();
    mutationObservers.clear();
    void queryClient.cancelQueries();
    queryClient.clear();
    queryClient.setQueryData(whoamiQuery.queryKey, { kind: "anonymous" });
    void router.navigate({ to: "/sign-in", replace: true });
  };
  const stopAccountInvalidation = registerAccountInvalidationHandler(resetInvalidAccount);
  const dispose = () => {
    stopAccountInvalidation();
    stopTrackingMutations();
  };
  return { queryClient, router, dispose };
}

declare module "@tanstack/react-router" {
  interface Register {
    router: ReturnType<typeof createApp>["router"];
  }
}
