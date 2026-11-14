import { beforeEach, expect, test, vi } from "vitest";
import { bindSensitiveAccountUrl, sensitiveAccountQueryParameters, sensitiveStateLease } from "./account-generation";
import {
  ACCOUNT_CHANGE_CHANNEL,
  ACCOUNT_CHANGE_SIGNAL_KEY,
  accountStorageKey,
  accountUiStorageKey,
  activateAccountStorage,
  clearSensitiveAccountState,
  DRAFT_RETENTION_MS,
  MAX_PERSISTED_DRAFTS,
  purgeLegacySensitiveStorage,
  registerAccountInvalidationHandler,
} from "./account-storage";
import { PERSISTED_FILE_CHARS, useDrafts } from "./drafts";
import { useFileDrafts } from "./file-drafts";
import { useUi } from "./store";
import { offerUndo, undoLatest, useThreadSelection, useThreadUndo } from "./thread-actions";

const CLUSTER_A = "c_01JCLUSTERA";
const CLUSTER_B = "c_01JCLUSTERB";
const USER_A = "00000000-0000-4000-8000-000000000001";
const USER_B = "00000000-0000-4000-8000-000000000002";

beforeEach(() => clearSensitiveAccountState());

type StorageMethod = "getItem" | "setItem" | "removeItem";

function failStorageCall(method: StorageMethod, position: number) {
  let calls = 0;
  const keys: string[] = [];
  const failed = (key: string) => {
    keys.push(key);
    calls++;
    if (calls === position) throw new DOMException("storage disabled", "SecurityError");
  };
  if (method === "getItem") {
    const original = Storage.prototype.getItem;
    const spy = vi.spyOn(Storage.prototype, method).mockImplementation(function (this: Storage, key) {
      failed(key);
      return original.call(this, key);
    });
    return { calls: () => calls, keys, restore: () => spy.mockRestore() };
  }
  if (method === "setItem") {
    const original = Storage.prototype.setItem;
    const spy = vi.spyOn(Storage.prototype, method).mockImplementation(function (this: Storage, key, value) {
      failed(key);
      original.call(this, key, value);
    });
    return { calls: () => calls, keys, restore: () => spy.mockRestore() };
  }
  const original = Storage.prototype.removeItem;
  const spy = vi.spyOn(Storage.prototype, method).mockImplementation(function (this: Storage, key) {
    failed(key);
    original.call(this, key);
  });
  return { calls: () => calls, keys, restore: () => spy.mockRestore() };
}

function draft(text: string) {
  useUi.getState().setDraft("thread-1", text);
  useDrafts.getState().setFiles("thread-1", [{ name: "secret.txt", media_type: "text/plain", data: btoa(text) }]);
}

function privateUi(prefix: string) {
  const ui = useUi.getState();
  ui.setOrg(`${prefix}-org`);
  ui.setLastProject(`${prefix}-project`);
  ui.showThread(`${prefix}-thread`);
  ui.inspectFile(`${prefix}-machine`, `/private/${prefix}/secret.ts`);
  ui.inspectPullRequest(`${prefix}/private-repository`, 37);
  ui.setDrawer({ open: true, height: 411, machine: `${prefix}-drawer-machine` });
  ui.toggleFavoriteModel(`${prefix}-model-account/private-model`);
}

test("does not load account state before identity is known", () => {
  const key = accountStorageKey(CLUSTER_A, USER_A);
  localStorage.setItem(key, JSON.stringify(record({ drafts: { "thread-1": "private" } })));
  expect(useUi.getState().drafts).toEqual({});
  expect(useDrafts.getState().files).toEqual({});
});

test("separates two users on one cluster and deletes the switched-away account", () => {
  activateAccountStorage(CLUSTER_A, USER_A);
  draft("alice");
  const alice = accountStorageKey(CLUSTER_A, USER_A);
  expect(localStorage.getItem(alice)).toContain("alice");

  activateAccountStorage(CLUSTER_A, USER_B);
  expect(useUi.getState().drafts).toEqual({});
  expect(useDrafts.getState().files).toEqual({});
  expect(localStorage.getItem(alice)).toBeNull();
  draft("bob");
  expect(localStorage.getItem(accountStorageKey(CLUSTER_A, USER_B))).toContain("bob");
});

test("separates one user across clusters", () => {
  activateAccountStorage(CLUSTER_A, USER_A);
  draft("cluster a");
  const old = accountStorageKey(CLUSTER_A, USER_A);
  activateAccountStorage(CLUSTER_B, USER_A);
  expect(useUi.getState().drafts).toEqual({});
  expect(localStorage.getItem(old)).toBeNull();
});

test("account metadata is scoped, cleared on switch, and restored only for the same identity", () => {
  activateAccountStorage(CLUSTER_A, USER_A);
  useUi.getState().setTheme("light");
  useUi.getState().setWordWrap(true);
  privateUi("alice");

  const global = localStorage.getItem("anastro.ui")!;
  const scopedKey = accountUiStorageKey(CLUSTER_A, USER_A);
  const scoped = localStorage.getItem(scopedKey)!;
  for (const secret of [
    "alice-org",
    "alice-project",
    "alice-thread",
    "alice-machine",
    "/private/alice/secret.ts",
    "alice/private-repository",
    "alice-drawer-machine",
    "alice-model-account/private-model",
  ]) {
    expect(global).not.toContain(secret);
    expect(scoped).toContain(secret);
  }
  expect(scoped).toContain('"number":37');

  activateAccountStorage(CLUSTER_A, USER_B);
  expect(useUi.getState()).toMatchObject({
    org: undefined,
    lastProject: undefined,
    thread: undefined,
    threads: {},
    inspector: { tab: null },
    tabs: [],
    drawers: {},
    favoriteModels: [],
    theme: "light",
    wordWrap: true,
  });
  expect(JSON.stringify(useUi.getState())).not.toContain("alice");
  expect(localStorage.getItem(scopedKey)).toBeNull();
  expect(localStorage.getItem("anastro.ui")).not.toContain("alice");

  privateUi("bob");
  const bobKey = accountUiStorageKey(CLUSTER_A, USER_B);
  expect(localStorage.getItem(bobKey)).toContain("bob/private-repository");
  clearSensitiveAccountState(false);
  expect(JSON.stringify(useUi.getState())).not.toContain("bob");
  expect(localStorage.getItem(bobKey)).toContain("bob/private-repository");

  activateAccountStorage(CLUSTER_A, USER_B);
  expect(useUi.getState()).toMatchObject({ org: "bob-org", lastProject: "bob-project", favoriteModels: ["bob-model-account/private-model"] });
  useUi.getState().showThread("bob-thread");
  expect(useUi.getState().tabs.map((tab) => tab.id)).toEqual([
    "file:bob-machine:/private/bob/secret.ts",
    "pr:bob/private-repository#37",
  ]);
  expect(useUi.getState().drawers["bob-thread"]).toEqual({ open: true, height: 411, machine: "bob-drawer-machine" });
});

test("old unscoped UI data is removed before hydration can expose it", async () => {
  const secrets = ["legacy-org", "legacy-project", "legacy-machine", "/legacy/private.ts", "legacy/private-repo", "legacy-account/model"];
  localStorage.setItem(
    "anastro.ui",
    JSON.stringify({
      version: 0,
      state: {
        theme: "light",
        wordWrap: true,
        org: secrets[0],
        lastProject: secrets[1],
        threads: {
          t1: {
            tabs: [
              { id: "file:legacy", kind: "file", machine: secrets[2], path: secrets[3] },
              { id: "pr:legacy", kind: "pr", repo: secrets[4], number: 9 },
            ],
            tab: "pr:legacy",
            machine: secrets[2],
            width: 600,
          },
        },
        drawers: { t1: { open: true, height: 400, machine: secrets[2] } },
        favoriteModels: [secrets[5]],
      },
    }),
  );
  const seen: string[] = [];
  const unsubscribe = useUi.subscribe((state) => seen.push(JSON.stringify(state)));
  try {
    await useUi.persist.rehydrate();
  } finally {
    unsubscribe();
  }

  expect(useUi.getState()).toMatchObject({ theme: "light", wordWrap: true, org: undefined, lastProject: undefined, threads: {}, drawers: {}, favoriteModels: [] });
  for (const secret of secrets) {
    expect(seen.every((state) => !state.includes(secret))).toBe(true);
    expect(localStorage.getItem("anastro.ui")).not.toContain(secret);
  }
});

test("a failed legacy rewrite clears memory and aborts the next account load", () => {
  activateAccountStorage(CLUSTER_A, USER_A);
  privateUi("alice");
  localStorage.setItem("anastro.ui", JSON.stringify({ version: 0, state: { theme: "light", org: "alice-unscoped" } }));
  localStorage.setItem(
    accountUiStorageKey(CLUSTER_A, USER_B),
    JSON.stringify({ version: 1, state: { org: "bob-org", lastProject: "bob-project", threads: {}, drawers: {}, favoriteModels: [] } }),
  );
  const originalSetItem = Storage.prototype.setItem;
  const set = vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (this: Storage, key, value) {
    if (key === "anastro.ui") throw new DOMException("storage full", "QuotaExceededError");
    return originalSetItem.call(this, key, value);
  });
  try {
    expect(() => activateAccountStorage(CLUSTER_A, USER_B)).toThrow("storage full");
  } finally {
    set.mockRestore();
  }

  expect(useUi.getState()).toMatchObject({ org: undefined, lastProject: undefined, threads: {}, drawers: {}, favoriteModels: [] });
  expect(JSON.stringify(useUi.getState())).not.toContain("alice");
  expect(JSON.stringify(useUi.getState())).not.toContain("bob");
});

test("a failed scoped UI removal clears memory and aborts the next account load", () => {
  activateAccountStorage(CLUSTER_A, USER_A);
  privateUi("alice");
  localStorage.setItem(
    accountUiStorageKey(CLUSTER_A, USER_B),
    JSON.stringify({ version: 1, state: { org: "bob-org", threads: {}, drawers: {}, favoriteModels: [] } }),
  );
  const aliceKey = accountUiStorageKey(CLUSTER_A, USER_A);
  const originalRemoveItem = Storage.prototype.removeItem;
  const remove = vi.spyOn(Storage.prototype, "removeItem").mockImplementation(function (this: Storage, key) {
    if (key === aliceKey) throw new DOMException("storage disabled", "SecurityError");
    return originalRemoveItem.call(this, key);
  });
  try {
    expect(() => activateAccountStorage(CLUSTER_A, USER_B)).toThrow("storage disabled");
  } finally {
    remove.mockRestore();
  }

  expect(useUi.getState()).toMatchObject({ org: undefined, lastProject: undefined, threads: {}, drawers: {}, favoriteModels: [] });
  expect(JSON.stringify(useUi.getState())).not.toContain("alice");
  expect(JSON.stringify(useUi.getState())).not.toContain("bob");
  expect(localStorage.getItem(aliceKey)).toContain("alice-org");
});

test("binds headerless browser transports to the loaded session", () => {
  activateAccountStorage(CLUSTER_A, USER_A, "session:loaded");

  expect(bindSensitiveAccountUrl("/v1/threads/t1/events?after=4")).toBe(
    "/v1/threads/t1/events?after=4&anastro_account_binding=session%3Aloaded",
  );
  expect(bindSensitiveAccountUrl("wss://cluster.example/v1/machines/m1/terminal?rows=24")).toBe(
    "wss://cluster.example/v1/machines/m1/terminal?rows=24&anastro_account_binding=session%3Aloaded",
  );
  expect(sensitiveAccountQueryParameters()).toEqual({ anastro_account_binding: "session:loaded" });
});

test("an unavailable account record fails closed to empty memory", () => {
  activateAccountStorage(CLUSTER_A, USER_A);
  draft("alice before switch");
  privateUi("alice");
  const get = vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
    throw new DOMException("storage disabled", "SecurityError");
  });
  try {
    activateAccountStorage(CLUSTER_A, USER_B);
  } finally {
    get.mockRestore();
  }
  expect(JSON.stringify(useUi.getState())).not.toContain("alice");
  expect(useUi.getState()).toMatchObject({ org: undefined, lastProject: undefined, threads: {}, drawers: {}, favoriteModels: [], drafts: {} });
});

test("reset clears memory and reports a mandatory global rewrite failure", () => {
  activateAccountStorage(CLUSTER_A, USER_A);
  draft("logout secret");
  useFileDrafts.setState({
    drafts: {
      "machine:path": { text: "edited", base: "original", sha256: "hash", bom: false, fsId: "snapshot", opened: 1 },
    },
  });
  const lease = sensitiveStateLease();
  const get = vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
    throw new DOMException("storage disabled", "SecurityError");
  });
  const set = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
    throw new DOMException("storage full", "QuotaExceededError");
  });
  const remove = vi.spyOn(Storage.prototype, "removeItem").mockImplementation(() => {
    throw new Error("monkey-patched storage failure");
  });
  try {
    expect(() => clearSensitiveAccountState()).toThrow("storage full");
    expect(get).not.toHaveBeenCalled();
    expect(set).toHaveBeenCalledWith(ACCOUNT_CHANGE_SIGNAL_KEY, expect.any(String));
    expect(remove).toHaveBeenCalledWith(accountStorageKey(CLUSTER_A, USER_A));
  } finally {
    get.mockRestore();
    set.mockRestore();
    remove.mockRestore();
  }

  expect(sensitiveStateLease()).toBe(lease + 1);
  expect(useUi.getState().drafts).toEqual({});
  expect(useDrafts.getState()).toMatchObject({ files: {}, stash: [] });
  expect(useFileDrafts.getState().drafts).toEqual({});
});

test("logout removes text, attachments and unsaved file edits before login", () => {
  activateAccountStorage(CLUSTER_A, USER_A);
  draft("logout secret");
  useFileDrafts.setState({
    drafts: {
      "machine:path": { text: "edited", base: "original", sha256: "hash", bom: false, fsId: "snapshot", opened: 1 },
    },
  });
  const key = accountStorageKey(CLUSTER_A, USER_A);
  clearSensitiveAccountState();
  expect(localStorage.getItem(key)).toBeNull();
  expect(useUi.getState().drafts).toEqual({});
  expect(useDrafts.getState()).toMatchObject({ files: {}, stash: [] });
  expect(useFileDrafts.getState().drafts).toEqual({});

  activateAccountStorage(CLUSTER_A, USER_B);
  expect(useUi.getState().drafts).toEqual({});
});

test("logout signals another tab when the account has no persisted drafts", () => {
  activateAccountStorage(CLUSTER_A, USER_A);
  expect(localStorage.getItem(accountStorageKey(CLUSTER_A, USER_A))).toBeNull();

  clearSensitiveAccountState();

  expect(localStorage.getItem(ACCOUNT_CHANGE_SIGNAL_KEY)).not.toBeNull();
});

test("repeated account invalidations always write a new signal", () => {
  clearSensitiveAccountState();
  const first = localStorage.getItem(ACCOUNT_CHANGE_SIGNAL_KEY);
  clearSensitiveAccountState();
  const second = localStorage.getItem(ACCOUNT_CHANGE_SIGNAL_KEY);

  expect(first).not.toBeNull();
  expect(second).not.toBe(first);
});

test("BroadcastChannel carries invalidation when localStorage writes throw", async () => {
  const peer = new BroadcastChannel(ACCOUNT_CHANGE_CHANNEL);
  const received = new Promise<unknown>((resolve) => peer.addEventListener("message", (event) => resolve(event.data), { once: true }));
  const setItem = vi.spyOn(Storage.prototype, "setItem").mockImplementation((key) => {
    if (key === ACCOUNT_CHANGE_SIGNAL_KEY) throw new DOMException("blocked", "SecurityError");
  });

  try {
    clearSensitiveAccountState();
    await expect(received).resolves.toMatchObject({ version: 2 });
  } finally {
    setItem.mockRestore();
    peer.close();
  }
});

test("duplicate transport delivery invalidates only once", () => {
  activateAccountStorage(CLUSTER_A, USER_A);
  const invalidated = vi.fn();
  const dispose = registerAccountInvalidationHandler(invalidated);
  const value = JSON.stringify({ version: 2, nonce: "same-message-on-both-transports" });

  window.dispatchEvent(new StorageEvent("storage", { key: ACCOUNT_CHANGE_SIGNAL_KEY, newValue: value, storageArea: localStorage }));
  window.dispatchEvent(new StorageEvent("storage", { key: ACCOUNT_CHANGE_SIGNAL_KEY, newValue: value, storageArea: localStorage }));

  expect(invalidated).toHaveBeenCalledTimes(1);
  dispose();
});

test("accepts a version-one signal from an older loaded tab", () => {
  activateAccountStorage(CLUSTER_A, USER_A);
  const invalidated = vi.fn();
  const dispose = registerAccountInvalidationHandler(invalidated);
  const value = JSON.stringify({ version: 1, source: "older-tab", sequence: 7 });

  window.dispatchEvent(new StorageEvent("storage", { key: ACCOUNT_CHANGE_SIGNAL_KEY, newValue: value, storageArea: localStorage }));

  expect(invalidated).toHaveBeenCalledTimes(1);
  dispose();
});

test("a crash or reload restores drafts only for the same identity", () => {
  activateAccountStorage(CLUSTER_A, USER_A);
  draft("recover me");
  useDrafts.getState().stashPrompt("stashed", []);
  clearSensitiveAccountState(false); // A reload loses memory, not localStorage.

  activateAccountStorage(CLUSTER_A, USER_A);
  expect(useUi.getState().drafts["thread-1"]).toBe("recover me");
  expect(useDrafts.getState().files["thread-1"][0].name).toBe("secret.txt");
  expect(useDrafts.getState().stash[0].text).toBe("stashed");
});

test("persisted state is isolated between loaded sessions for the same user", () => {
  const firstBinding = "session:first";
  const secondBinding = "session:second";
  const firstDraftKey = accountStorageKey(CLUSTER_A, USER_A, firstBinding);
  const firstUiKey = accountUiStorageKey(CLUSTER_A, USER_A, firstBinding);

  activateAccountStorage(CLUSTER_A, USER_A, firstBinding);
  draft("first session");
  privateUi("first");
  clearSensitiveAccountState(false);

  activateAccountStorage(CLUSTER_A, USER_A, secondBinding);
  expect(useUi.getState()).toMatchObject({ drafts: {}, org: undefined, lastProject: undefined, threads: {} });
  expect(useDrafts.getState()).toMatchObject({ files: {}, stash: [] });
  draft("second session");
  privateUi("second");
  expect(accountStorageKey(CLUSTER_A, USER_A, secondBinding)).not.toBe(firstDraftKey);
  expect(accountUiStorageKey(CLUSTER_A, USER_A, secondBinding)).not.toBe(firstUiKey);
  expect(localStorage.getItem(firstDraftKey)).toContain("first session");
  expect(localStorage.getItem(firstUiKey)).toContain("first-org");
  clearSensitiveAccountState(false);

  activateAccountStorage(CLUSTER_A, USER_A, firstBinding);
  expect(useUi.getState().drafts["thread-1"]).toBe("first session");
  expect(useUi.getState()).toMatchObject({ org: "first-org", lastProject: "first-project" });
  expect(JSON.stringify(useUi.getState())).not.toContain("second");
  expect(useDrafts.getState().files["thread-1"][0].name).toBe("secret.txt");
});

test("storage events sync valid same-account drafts and reject invalid account records", () => {
  activateAccountStorage(CLUSTER_A, USER_A);
  const key = accountStorageKey(CLUSTER_A, USER_A);
  const invalidated = vi.fn();
  const dispose = registerAccountInvalidationHandler(invalidated);
  const updated = JSON.stringify(record({ drafts: { "thread-1": "from another tab" } }));
  localStorage.setItem(key, updated);
  window.dispatchEvent(new StorageEvent("storage", { key, newValue: updated, storageArea: localStorage }));
  expect(useUi.getState().drafts).toEqual({ "thread-1": "from another tab" });
  expect(invalidated).not.toHaveBeenCalled();

  localStorage.setItem(key, "not json");
  window.dispatchEvent(new StorageEvent("storage", { key, newValue: "not json", storageArea: localStorage }));
  expect(useUi.getState().drafts).toEqual({});
  expect(localStorage.getItem(key)).toBeNull();
  expect(invalidated).toHaveBeenCalledTimes(1);
  dispose();
});

test("a remote invalid record finishes cleanup without echo when removal throws", () => {
  activateAccountStorage(CLUSTER_A, USER_A);
  draft("remote secret");
  const key = accountStorageKey(CLUSTER_A, USER_A);
  const invalidated = vi.fn();
  const dispose = registerAccountInvalidationHandler(invalidated);
  const signal = localStorage.getItem(ACCOUNT_CHANGE_SIGNAL_KEY);
  const failure = failStorageCall("removeItem", 1);
  try {
    window.dispatchEvent(new StorageEvent("storage", { key, newValue: "not json", storageArea: localStorage }));
  } finally {
    failure.restore();
  }

  expect(failure.calls()).toBe(2);
  expect(useUi.getState().drafts).toEqual({});
  expect(useDrafts.getState().files).toEqual({});
  expect(invalidated).toHaveBeenCalledTimes(1);
  expect(localStorage.getItem(ACCOUNT_CHANGE_SIGNAL_KEY)).toBe(signal);

  window.dispatchEvent(new StorageEvent("storage", { key, newValue: null, storageArea: localStorage }));
  expect(invalidated).toHaveBeenCalledTimes(1);
  dispose();
});

test("unexpected memory cleanup errors are not masked as storage failures", () => {
  activateAccountStorage(CLUSTER_A, USER_A);
  draft("ALICE SECRET");
  let restored = false;
  offerUndo("Discarded", () => {
    restored = true;
    draft("ALICE SECRET");
  });
  useThreadSelection.setState({ ids: ["alice-thread"], anchor: "alice-thread" });
  const failure = new Error("broken state store");
  const setState = vi.spyOn(useFileDrafts, "setState").mockImplementation(() => {
    throw failure;
  });
  try {
    expect(() => clearSensitiveAccountState()).toThrow(failure);
  } finally {
    setState.mockRestore();
  }
  expect(useThreadUndo.getState().notice).toBeNull();
  expect(useThreadSelection.getState()).toEqual({ ids: [], anchor: undefined });
  expect(undoLatest()).toBe(false);
  expect(restored).toBe(false);
  expect(useUi.getState().drafts).toEqual({});
  expect(useDrafts.getState().files).toEqual({});

  activateAccountStorage(CLUSTER_A, USER_B);
  expect(undoLatest()).toBe(false);
  expect(restored).toBe(false);
});

test("an account-change signal preserves drafts while invalidating memory and the app", () => {
  activateAccountStorage(CLUSTER_A, USER_A);
  draft("keep for Alice");
  const key = accountStorageKey(CLUSTER_A, USER_A);
  const persisted = localStorage.getItem(key);
  const invalidated = vi.fn();
  const dispose = registerAccountInvalidationHandler(invalidated);

  window.dispatchEvent(
    new StorageEvent("storage", {
      key: ACCOUNT_CHANGE_SIGNAL_KEY,
      newValue: JSON.stringify({ version: 1, source: "other-tab", sequence: 1 }),
      storageArea: localStorage,
    }),
  );

  expect(useUi.getState().drafts).toEqual({});
  expect(useDrafts.getState().files).toEqual({});
  expect(localStorage.getItem(key)).toBe(persisted);
  expect(invalidated).toHaveBeenCalledTimes(1);

  window.dispatchEvent(new StorageEvent("storage", { key, oldValue: persisted, newValue: null, storageArea: localStorage }));
  expect(invalidated).toHaveBeenCalledTimes(1);
  dispose();
});

test("a storage clear invalidates only the latest app handler", () => {
  activateAccountStorage(CLUSTER_A, USER_A);
  const stale = vi.fn();
  const current = vi.fn();
  const disposeStale = registerAccountInvalidationHandler(stale);
  const disposeCurrent = registerAccountInvalidationHandler(current);
  disposeStale();
  localStorage.clear();
  window.dispatchEvent(new StorageEvent("storage", { key: null, newValue: null, storageArea: localStorage }));
  expect(stale).not.toHaveBeenCalled();
  expect(current).toHaveBeenCalledTimes(1);
  disposeCurrent();
});

test("legacy unscoped records are deleted instead of assigned to a user", () => {
  useUi.getState().setTheme("dark");
  localStorage.setItem("anastro.drafts", JSON.stringify({ state: { files: { t: [{ data: "old secret" }] } } }));
  localStorage.setItem("anastro.ui", JSON.stringify({ state: { theme: "dark", drafts: { t: "old draft" } }, version: 0 }));
  purgeLegacySensitiveStorage();
  expect(localStorage.getItem("anastro.drafts")).toBeNull();
  expect(JSON.parse(localStorage.getItem("anastro.ui")!).state).toMatchObject({ theme: "dark" });
  expect(localStorage.getItem("anastro.ui")).not.toContain("old draft");

  activateAccountStorage(CLUSTER_A, USER_A);
  expect(useUi.getState().drafts).toEqual({});
});

test("expired drafts and attachment blobs are cleaned during restoration", () => {
  const now = new Date("2026-11-13T12:00:00Z").getTime();
  vi.spyOn(Date, "now").mockReturnValue(now);
  const key = accountStorageKey(CLUSTER_A, USER_A);
  localStorage.setItem(
    key,
    JSON.stringify(
      record({
        touched: { old: now - DRAFT_RETENTION_MS - 1, live: now },
        drafts: { old: "expired", live: "kept" },
        files: {
          old: [{ name: "old.bin", media_type: "application/octet-stream", data: "old blob" }],
          live: [
            { name: "fits.bin", media_type: "application/octet-stream", data: "x".repeat(PERSISTED_FILE_CHARS) },
            { name: "overflow.bin", media_type: "application/octet-stream", data: "x" },
          ],
        },
      }),
    ),
  );

  activateAccountStorage(CLUSTER_A, USER_A);
  expect(useUi.getState().drafts).toEqual({ live: "kept" });
  expect(useDrafts.getState().files.live.map((file) => file.name)).toEqual(["fits.bin"]);
  expect(useDrafts.getState().files.old).toBeUndefined();
  expect(localStorage.getItem(key)).not.toContain("old blob");
  vi.restoreAllMocks();
});

test("retains only the most recently touched draft records", () => {
  const now = Date.now();
  const drafts = Object.fromEntries(Array.from({ length: MAX_PERSISTED_DRAFTS + 2 }, (_, i) => [`t${i}`, `draft ${i}`]));
  const touched = Object.fromEntries(Object.keys(drafts).map((key, i) => [key, now - i]));
  const key = accountStorageKey(CLUSTER_A, USER_A);
  localStorage.setItem(key, JSON.stringify(record({ drafts, touched })));
  activateAccountStorage(CLUSTER_A, USER_A);
  expect(Object.keys(useUi.getState().drafts)).toHaveLength(MAX_PERSISTED_DRAFTS);
  expect(useUi.getState().drafts.t0).toBe("draft 0");
  expect(useUi.getState().drafts[`t${MAX_PERSISTED_DRAFTS + 1}`]).toBeUndefined();
});

function record(overrides: Partial<{
  touched: Record<string, number>;
  drafts: Record<string, string>;
  files: Record<string, { name: string; media_type: string; data: string }[]>;
  stash: unknown[];
}> = {}) {
  const now = Date.now();
  const drafts = overrides.drafts ?? {};
  const files = overrides.files ?? {};
  return {
    version: 1,
    savedAt: now,
    touched: overrides.touched ?? Object.fromEntries([...new Set([...Object.keys(drafts), ...Object.keys(files)])].map((key) => [key, now])),
    drafts,
    files,
    stash: overrides.stash ?? [],
  };
}
