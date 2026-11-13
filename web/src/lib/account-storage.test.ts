import { expect, test, vi } from "vitest";
import {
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
