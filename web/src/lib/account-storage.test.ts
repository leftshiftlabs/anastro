import { expect, test, vi } from "vitest";
import { bindSensitiveAccountUrl, sensitiveAccountQueryParameters, sensitiveStateLease } from "./account-generation";
import {
  ACCOUNT_CHANGE_CHANNEL,
  ACCOUNT_CHANGE_SIGNAL_KEY,
  accountStorageKey,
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

const CLUSTER_A = "c_01JCLUSTERA";
const CLUSTER_B = "c_01JCLUSTERB";
const USER_A = "00000000-0000-4000-8000-000000000001";
const USER_B = "00000000-0000-4000-8000-000000000002";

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

test("an account replacement finishes at every throwing storage call position", () => {
  const cases: { method: StorageMethod; positions: number[]; calls: number }[] = [
    { method: "getItem", positions: [1], calls: 1 },
    { method: "setItem", positions: [1, 2, 3, 4], calls: 4 },
    { method: "removeItem", positions: [1], calls: 1 },
  ];

  for (const { method, positions, calls } of cases) {
    for (const position of positions) {
      clearSensitiveAccountState();
      localStorage.clear();
      activateAccountStorage(CLUSTER_A, USER_A);
      draft("alice before switch");
      const alice = accountStorageKey(CLUSTER_A, USER_A);
      const bob = accountStorageKey(CLUSTER_A, USER_B);
      localStorage.setItem(bob, JSON.stringify(record({ drafts: { "thread-1": "bob saved draft" } })));
      const bobBefore = localStorage.getItem(bob);
      const lease = sensitiveStateLease();
      const failure = failStorageCall(method, position);
      let result: void = undefined;
      try {
        result = activateAccountStorage(CLUSTER_A, USER_B);
      } finally {
        failure.restore();
      }

      expect(result).toBeUndefined();
      expect(failure.calls()).toBe(calls);
      expect(sensitiveStateLease()).toBe(lease + 1);
      expect(localStorage.getItem(bob)).toContain("bob saved draft");
      if (method === "getItem") expect(localStorage.getItem(bob)).toBe(bobBefore);
      if (method === "getItem") expect(useUi.getState().drafts).toEqual({});
      else expect(useUi.getState().drafts).toEqual({ "thread-1": "bob saved draft" });
      expect(failure.keys.filter((key) => key === ACCOUNT_CHANGE_SIGNAL_KEY)).toHaveLength(method === "setItem" ? 1 : 0);

      draft("bob after switch");
      expect(localStorage.getItem(bob)).toContain("bob after switch");
      expect(localStorage.getItem(alice) ?? "").not.toContain("bob after switch");
    }
  }
});

test("reset completes once when every local storage method throws", () => {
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
  let result: void = undefined;
  try {
    result = clearSensitiveAccountState();
    expect(result).toBeUndefined();
    expect(get).not.toHaveBeenCalled();
    expect(set).toHaveBeenCalledTimes(2);
    expect(set).toHaveBeenCalledWith(ACCOUNT_CHANGE_SIGNAL_KEY, expect.any(String));
    expect(remove).toHaveBeenCalledTimes(1);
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

  expect(failure.calls()).toBe(1);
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
  const failure = new Error("broken state store");
  const setState = vi.spyOn(useFileDrafts, "setState").mockImplementation(() => {
    throw failure;
  });
  try {
    expect(() => clearSensitiveAccountState()).toThrow(failure);
  } finally {
    setState.mockRestore();
  }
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
  localStorage.setItem("anastro.drafts", JSON.stringify({ state: { files: { t: [{ data: "old secret" }] } } }));
  localStorage.setItem("anastro.ui", JSON.stringify({ state: { theme: "dark", drafts: { t: "old draft" } }, version: 0 }));
  purgeLegacySensitiveStorage();
  expect(localStorage.getItem("anastro.drafts")).toBeNull();
  expect(JSON.parse(localStorage.getItem("anastro.ui")!).state).toEqual({ theme: "dark" });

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
