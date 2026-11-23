// Settings search, as T3 Code's settingsSearch.ts (MIT; see THIRD_PARTY_NOTICES.md):
// every setting by its title, its page and words for it; a result opens its
// page at its row.

export type SettingsPath =
  | "/settings"
  | "/settings/devices"
  | "/settings/keys"
  | "/settings/appearance"
  | "/settings/interface"
  | "/settings/notifications"
  | "/settings/assistant"
  | "/settings/defaults"
  | "/settings/keybindings"
  | "/settings/diff"
  | "/settings/threads"
  | "/settings/archived"
  | "/settings/usage"
  | "/settings/about"
  | "/settings/org"
  | "/settings/members"
  | "/settings/inference"
  | "/settings/mcp"
  | "/settings/secrets"
  | "/settings/github"
  | "/settings/linear";

export const SETTINGS_SECTION_LABELS: Record<SettingsPath, string> = {
  "/settings": "Account",
  "/settings/devices": "Devices",
  "/settings/keys": "API keys",
  "/settings/appearance": "Appearance",
  "/settings/interface": "Interface",
  "/settings/notifications": "Notifications",
  "/settings/assistant": "Assistant",
  "/settings/defaults": "Defaults",
  "/settings/keybindings": "Keybindings",
  "/settings/diff": "Diff",
  "/settings/threads": "Threads",
  "/settings/archived": "Archived threads",
  "/settings/usage": "Usage",
  "/settings/about": "About",
  "/settings/org": "General",
  "/settings/members": "Members",
  "/settings/inference": "Inference",
  "/settings/mcp": "Connectors",
  "/settings/secrets": "Secrets",
  "/settings/github": "GitHub",
  "/settings/linear": "Linear",
};

export type SettingsSearchItem = { id: string; title: string; to: SettingsPath; terms?: string[] };

export const SETTINGS_SEARCH_ITEMS: SettingsSearchItem[] = [
  { id: "approve-device", title: "Approve a device", to: "/settings/devices", terms: ["login", "join", "pair"] },
  { id: "devices", title: "Devices", to: "/settings/devices", terms: ["anastroctl", "laptop"] },
  { id: "api-keys", title: "API keys", to: "/settings/keys", terms: ["key", "token", "automation", "ci"] },
  { id: "theme", title: "Theme", to: "/settings/appearance", terms: ["appearance", "dark", "light", "system", "mode", "color scheme"] },
  { id: "contrast", title: "Contrast", to: "/settings/appearance", terms: ["accessibility", "borders", "text"] },
  { id: "effort-display", title: "Effort display", to: "/settings/appearance", terms: ["reasoning", "bars", "thinking"] },
  { id: "thread-details-items", title: "Thread details", to: "/settings/appearance", terms: ["card", "lineage", "usage", "context window", "changes"] },
  { id: "interface-font", title: "Interface font", to: "/settings/appearance", terms: ["typography", "font family", "sans"] },
  { id: "prompt-font", title: "Prompt font", to: "/settings/appearance", terms: ["typography", "composer", "font family"] },
  { id: "code-font", title: "Code font", to: "/settings/appearance", terms: ["typography", "monospace", "font family", "diff"] },
  { id: "terminal-font", title: "Terminal font", to: "/settings/appearance", terms: ["typography", "monospace", "font family", "ghostty"] },
  { id: "timestamp-format", title: "Timestamp format", to: "/settings/interface", terms: ["time", "clock", "12 hour", "24 hour"] },
  { id: "chat-width", title: "Chat width", to: "/settings/interface", terms: ["wide", "full", "comfortable"] },
  { id: "tool-calls", title: "Tool calls in chat", to: "/settings/interface", terms: ["work log", "hide"] },
  { id: "word-wrap", title: "Wrap code lines", to: "/settings/interface", terms: ["word wrap", "code blocks"] },
  { id: "math", title: "Render math", to: "/settings/interface", terms: ["latex", "katex"] },
  { id: "send-shortcut", title: "Send shortcut", to: "/settings/interface", terms: ["enter", "composer"] },
  { id: "follow-up", title: "Follow-up behavior", to: "/settings/interface", terms: ["steer", "queue"] },
  { id: "diff-file-state", title: "Default diff file state", to: "/settings/interface", terms: ["collapsed", "expanded"] },
  { id: "terminal-font-size", title: "Terminal font size", to: "/settings/interface", terms: ["ghostty", "text size"] },
  { id: "thread-notifications", title: "Thread notifications", to: "/settings/notifications", terms: ["desktop", "sound", "alert", "finished", "approval"] },
  { id: "in-app-notifications", title: "In-app notifications", to: "/settings/notifications", terms: ["toast"] },
  { id: "title-badge", title: "Tab title badge", to: "/settings/notifications", terms: ["count", "waiting", "favicon"] },
  { id: "assistant-projects", title: "What your assistant watches", to: "/settings/assistant", terms: ["assistant", "projects", "watch"] },
  { id: "assistant-pause", title: "Pause your assistant", to: "/settings/assistant", terms: ["assistant", "pause", "resume", "quiet"] },
  { id: "assistant-off", title: "Turn off your assistant", to: "/settings/assistant", terms: ["assistant", "forget", "memory", "delete"] },
  { id: "assistant-model", title: "Assistant model", to: "/settings/assistant", terms: ["assistant", "background runs", "cheaper"] },
  { id: "phone-notifications", title: "Phone notifications", to: "/settings/notifications", terms: ["iphone", "push", "apns", "ios", "test notification"] },
  { id: "default-model", title: "Default model", to: "/settings/defaults", terms: ["new thread", "model"] },
  { id: "default-access", title: "Default access mode", to: "/settings/defaults", terms: ["supervised", "full access", "permissions", "runtime mode"] },
  { id: "keybindings", title: "Keybindings", to: "/settings/keybindings", terms: ["shortcuts", "keyboard", "hotkeys"] },
  { id: "diff-layout", title: "Default diff layout", to: "/settings/diff", terms: ["split", "stacked", "unified"] },
  { id: "diff-whitespace", title: "Hide whitespace changes", to: "/settings/diff", terms: ["whitespace", "ignore"] },
  { id: "hide-test-files", title: "Hide test files", to: "/settings/diff", terms: ["tests", "fixtures", "mocks"] },
  { id: "proactive-diff", title: "Open the diff when a turn changes files", to: "/settings/diff", terms: ["proactive", "panel", "automatically"] },
  { id: "auto-settle", title: "Auto-settle inactive threads", to: "/settings/threads", terms: ["settle", "idle", "days"] },
  { id: "archived-threads", title: "Archived threads", to: "/settings/archived", terms: ["unarchive", "restore"] },
  { id: "usage", title: "Usage", to: "/settings/usage", terms: ["tokens", "requests", "cost", "spend"] },
  { id: "app-version", title: "Version", to: "/settings/about", terms: ["about", "release"] },
  { id: "app-build", title: "Build", to: "/settings/about", terms: ["about", "commit", "hash", "sha"] },
  { id: "open-source-licenses", title: "Open-source licenses", to: "/settings/about", terms: ["notices", "third party", "legal"] },
  { id: "welcome", title: "Welcome", to: "/settings/about", terms: ["getting started", "onboarding"] },
  { id: "orgs", title: "Your orgs", to: "/settings/org", terms: ["organization", "new org", "create org", "switch", "team", "workspace"] },
  { id: "org-name", title: "Org name", to: "/settings/org", terms: ["organization", "rename", "delete org"] },
  { id: "members", title: "Members", to: "/settings/members", terms: ["invite", "roles", "people"] },
  { id: "inference", title: "Inference accounts", to: "/settings/inference", terms: ["openai", "anthropic", "codex", "claude", "antigravity", "gemini", "google", "subscription", "setup-token", "api key", "models"] },
  { id: "mcp", title: "Connectors", to: "/settings/mcp", terms: ["mcp", "mcp servers", "tools", "integrations"] },
  { id: "github-app", title: "GitHub App", to: "/settings/github", terms: ["git", "installations", "install", "clone", "push"] },
  { id: "board-notices-review", title: "Board notifications", to: "/settings/notifications", terms: ["boards", "review", "gate", "trigger", "source", "blocked"] },
  { id: "linear-workspaces", title: "Linear workspaces", to: "/settings/linear", terms: ["linear", "issues", "teams", "webhook", "oauth"] },
  { id: "github-repos", title: "Repositories", to: "/settings/github", terms: ["github", "git", "repos", "read-write", "project"] },
  { id: "github-account", title: "GitHub account", to: "/settings", terms: ["link", "commits", "author", "email", "github"] },
  { id: "onepassword", title: "1Password connections", to: "/settings/secrets", terms: ["connect", "service account", "token", "vault", "write vault"] },
  { id: "secret-saves", title: "Agents save secrets", to: "/settings/secrets", terms: ["save", "approval", "1password"] },
  { id: "git-author", title: "Commit author", to: "/settings/github", terms: ["git", "committer", "identity", "email", "bot"] },
  { id: "git-branch-prefix", title: "Branch prefix", to: "/settings/github", terms: ["git", "branches", "anastro/"] },
  { id: "git-trailers", title: "Commit trailers", to: "/settings/github", terms: ["git", "co-authored-by", "signing"] },
  { id: "secrets", title: "Secrets", to: "/settings/secrets", terms: ["bindings", "approvals", "vault", "1password"] },
];

const normalize = (s: string) => s.toLowerCase().replace(/\s+/g, " ").trim();

/** The settings matching every word of `query`, best first (T3 Code's searchSettings). */
export function searchSettings(query: string, items: readonly SettingsSearchItem[] = SETTINGS_SEARCH_ITEMS): SettingsSearchItem[] {
  const q = normalize(query);
  if (!q) return [];
  const tokens = q.split(" ");
  return items
    .flatMap((item, index) => {
      const title = normalize(item.title);
      const fields = [title, normalize(SETTINGS_SECTION_LABELS[item.to]), ...(item.terms ?? []).map(normalize)];
      if (!tokens.every((t) => fields.some((f) => f.includes(t)))) return [];
      const phrase = fields.some((f) => f.includes(q));
      const rank =
        title === q ? 5 : title.startsWith(q) ? 4 : title.includes(q) ? 3 : tokens.every((t) => title.includes(t)) ? 2 : phrase ? 1 : 0;
      return [{ item, index, rank }];
    })
    .sort((a, b) => b.rank - a.rank || a.index - b.index)
    .map(({ item }) => item);
}
