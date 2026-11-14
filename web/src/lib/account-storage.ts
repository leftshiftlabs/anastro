import { useFileDrafts } from "./file-drafts";
import { MAX_STASH, PERSISTED_FILE_CHARS, type DraftFile, type StashEntry, useDrafts, withinFileBudget } from "./drafts";
import {
  clearSensitiveAccountBinding,
  invalidateSensitiveAccount,
  invalidateSensitiveStateLeases,
  notifySensitiveAccountInvalidated,
  registerSensitiveStateResetter,
  setSensitiveAccountBinding,
} from "./account-generation";
import { useUi } from "./store";
import { closeTerminals } from "./terminals";

export { registerAccountInvalidationHandler, sensitiveStateLease, sensitiveStateLeaseIsCurrent } from "./account-generation";

/** Account-owned browser state is discarded after this long without a change. */
export const DRAFT_RETENTION_MS = 30 * 24 * 60 * 60 * 1_000;
/** Bound abandoned text records as well as attachment bytes. */
export const MAX_PERSISTED_DRAFTS = 100;
export const PERSISTED_TEXT_CHARS = 1_000_000;

const PREFIX = "anastro.account-drafts.v1";
/** Cross-tab account changes must not depend on an account having a draft. */
export const ACCOUNT_CHANGE_SIGNAL_KEY = "anastro.account-change.v1";
export const ACCOUNT_CHANGE_CHANNEL = "anastro.account-change.v1";
const LEGACY_LOCAL_KEYS = ["anastro.drafts"];
const LEGACY_DATABASES = ["anastro.drafts", "anastro.attachments", "anastro.uploads"];

type Scope = { cluster: string; user: string; key: string };
type AccountRecord = {
  version: 1;
  savedAt: number;
  touched: Record<string, number>;
  drafts: Record<string, string>;
  files: Record<string, DraftFile[]>;
  stash: StashEntry[];
};

let active: Scope | undefined;
let touched: Record<string, number> = {};
let changing = false;
let previousDrafts = useUi.getState().drafts;
let previousFiles = useDrafts.getState().files;
let previousStash = useDrafts.getState().stash;
let accountChangeSequence = 0;
let accountChangeChannel: BroadcastChannel | undefined;
const seenAccountChanges = new Set<string>();
const MAX_SEEN_ACCOUNT_CHANGES = 256;

const storage = () => {
  try {
    return typeof localStorage === "undefined" ? undefined : localStorage;
  } catch {
    return undefined;
  }
};

type StoredValue = { available: true; value: string | null } | { available: false };

/** Keep browser persistence failures inside the individual storage operation. */
function storedValue(key: string): StoredValue {
  const local = storage();
  if (!local) return { available: false };
  try {
    return { available: true, value: local.getItem(key) };
  } catch {
    return { available: false };
  }
}

function storeValue(key: string, value: string) {
  try {
    storage()?.setItem(key, value);
  } catch {
    // Persistence is best effort. Account-owned memory remains isolated.
  }
}

function removeStoredValue(key: string) {
  try {
    storage()?.removeItem(key);
  } catch {
    // Persistence is best effort. Mandatory invalidation must keep running.
  }
}

/** The exact localStorage key for one cluster and authenticated user UUID. */
export const accountStorageKey = (cluster: string, user: string) => `${PREFIX}:${encodeURIComponent(cluster)}:${encodeURIComponent(user)}`;

function accountChangeNonce() {
  try {
    return crypto.randomUUID();
  } catch {
    accountChangeSequence++;
    return `${Date.now().toString(36)}-${accountChangeSequence.toString(36)}-${Math.random().toString(36).slice(2)}`;
  }
}

function rememberAccountChange(nonce: string) {
  if (seenAccountChanges.has(nonce)) return false;
  seenAccountChanges.add(nonce);
  if (seenAccountChanges.size > MAX_SEEN_ACCOUNT_CHANGES) seenAccountChanges.delete(seenAccountChanges.values().next().value!);
  return true;
}

function receiveAccountChange(value: unknown) {
  if (!value || typeof value !== "object") return;
  const message = value as { version?: unknown; nonce?: unknown; source?: unknown; sequence?: unknown };
  let nonce: string;
  if (message.version === 2 && typeof message.nonce === "string" && message.nonce.length > 0 && message.nonce.length <= 128) {
    nonce = message.nonce;
  } else if (
    message.version === 1 &&
    typeof message.source === "string" &&
    message.source.length > 0 &&
    message.source.length <= 128 &&
    typeof message.sequence === "number" &&
    Number.isSafeInteger(message.sequence)
  ) {
    nonce = `v1:${message.source}:${message.sequence}`;
  } else {
    return;
  }
  if (!rememberAccountChange(nonce)) return;
  invalidateSensitiveAccount();
}

function parseAccountChange(raw: string | null) {
  if (!raw) return;
  try {
    receiveAccountChange(JSON.parse(raw));
  } catch {
    // Cross-tab messages are untrusted invalidation hints.
  }
}

/** Send the same data-free invalidation hint over every available transport. */
function signalAccountChange() {
  const message = { version: 2, nonce: accountChangeNonce() };
  rememberAccountChange(message.nonce);
  storeValue(ACCOUNT_CHANGE_SIGNAL_KEY, JSON.stringify(message));
  try {
    accountChangeChannel?.postMessage(message);
  } catch {
    // The server rejects requests whose cookie no longer matches this tab.
  }
}

function changedKeys<T>(before: Record<string, T>, after: Record<string, T>): string[] {
  const keys = new Set([...Object.keys(before), ...Object.keys(after)]);
  return [...keys].filter((key) => before[key] !== after[key]);
}

function note(keys: string[]) {
  if (!active || changing || keys.length === 0) return;
  const now = Date.now();
  for (const key of keys) touched[key] = now;
  persistAccountState();
}

useUi.subscribe((state) => {
  const before = previousDrafts;
  previousDrafts = state.drafts;
  note(changedKeys(before, state.drafts));
});

useDrafts.subscribe((state) => {
  const files = previousFiles;
  const stash = previousStash;
  previousFiles = state.files;
  previousStash = state.stash;
  const changed = changedKeys(files, state.files);
  if (changed.length) note(changed);
  else if (stash !== state.stash && active && !changing) persistAccountState();
});

function validFile(value: unknown): value is DraftFile {
  if (!value || typeof value !== "object") return false;
  const file = value as Partial<DraftFile>;
  return typeof file.name === "string" && typeof file.media_type === "string" && typeof file.data === "string";
}

function validStash(value: unknown): value is StashEntry {
  if (!value || typeof value !== "object") return false;
  const entry = value as Partial<StashEntry>;
  return typeof entry.id === "string" && typeof entry.at === "number" && typeof entry.text === "string" && Array.isArray(entry.files);
}

function recordObject(value: unknown): value is Record<string, unknown> {
  return !!value && typeof value === "object" && !Array.isArray(value);
}

function parseRecord(raw: string): AccountRecord | undefined {
  try {
    const value = JSON.parse(raw) as Partial<AccountRecord>;
    if (value.version !== 1 || !recordObject(value.drafts) || !recordObject(value.files) || !recordObject(value.touched) || !Array.isArray(value.stash)) {
      return undefined;
    }
    return clean({
      version: 1,
      savedAt: typeof value.savedAt === "number" ? value.savedAt : Date.now(),
      touched: value.touched,
      drafts: value.drafts,
      files: value.files,
      stash: value.stash,
    });
  } catch {
    return undefined;
  }
}

function readRecord(key: string): { available: boolean; record?: AccountRecord } {
  const result = storedValue(key);
  if (!result.available) return { available: false };
  if (result.value === null) return { available: true };
  const record = parseRecord(result.value);
  if (!record) removeStoredValue(key);
  return { available: true, record };
}

function clean(record: AccountRecord): AccountRecord {
  const now = Date.now();
  const live = new Set([...Object.keys(record.drafts), ...Object.keys(record.files)]);
  const keys = [...live]
    .filter((key) => typeof record.touched[key] === "number" && now - record.touched[key] <= DRAFT_RETENTION_MS)
    .sort((a, b) => record.touched[b]! - record.touched[a]!)
    .slice(0, MAX_PERSISTED_DRAFTS);
  const allowed = new Set(keys);
  const textBudget = { left: PERSISTED_TEXT_CHARS };
  const drafts: Record<string, string> = {};
  const files: Record<string, DraftFile[]> = {};
  const fileBudget = { left: PERSISTED_FILE_CHARS };
  for (const key of keys) {
    const text = record.drafts[key];
    if (typeof text === "string" && text.length <= textBudget.left) {
      drafts[key] = text;
      textBudget.left -= text.length;
    }
    const list = record.files[key];
    if (Array.isArray(list)) {
      const kept = withinFileBudget(list.filter(validFile), fileBudget);
      if (kept.length) files[key] = kept;
    }
  }
  const stash: StashEntry[] = [];
  for (const entry of record.stash
    .filter(validStash)
    .filter((entry) => now - entry.at <= DRAFT_RETENTION_MS)
    .sort((a, b) => b.at - a.at)
    .slice(0, MAX_STASH)) {
    if (entry.text.length > textBudget.left) continue;
    textBudget.left -= entry.text.length;
    stash.push({ ...entry, files: withinFileBudget(entry.files.filter(validFile), fileBudget) });
  }
  return {
    version: 1,
    savedAt: now,
    touched: Object.fromEntries(Object.entries(record.touched).filter(([key]) => allowed.has(key))),
    drafts,
    files,
    stash,
  };
}

function hasContent(record: AccountRecord) {
  return Object.keys(record.drafts).length > 0 || Object.keys(record.files).length > 0 || record.stash.length > 0;
}

function persistAccountState() {
  if (!active || changing) return;
  const record = clean({
    version: 1,
    savedAt: Date.now(),
    touched,
    drafts: useUi.getState().drafts,
    files: useDrafts.getState().files,
    stash: useDrafts.getState().stash,
  });
  touched = record.touched;
  if (hasContent(record)) storeValue(active.key, JSON.stringify(record));
  else removeStoredValue(active.key);
}

function replaceMemory(record?: AccountRecord) {
  changing = true;
  try {
    const drafts = record?.drafts ?? {};
    const files = record?.files ?? {};
    const stash = record?.stash ?? [];
    useUi.setState({ drafts });
    useDrafts.setState({ files, stash });
    useFileDrafts.setState({ drafts: {} });
    closeTerminals(() => false);
    previousDrafts = drafts;
    previousFiles = files;
    previousStash = stash;
  } finally {
    changing = false;
  }
}

/**
 * Load account-owned state after `whoami` identifies both the cluster and
 * user. Switching either deletes the old account's local copy first.
 */
export function activateAccountStorage(cluster: string, user: string, binding?: string) {
  const key = accountStorageKey(cluster, user);
  if (active?.key === key) {
    setSensitiveAccountBinding(binding);
    return;
  }
  invalidateSensitiveStateLeases();
  clearSensitiveAccountBinding();
  const previous = active;
  active = undefined;
  touched = {};
  replaceMemory();
  if (previous) {
    signalAccountChange();
    removeStoredValue(previous.key);
  }
  active = { cluster, user, key };
  const result = readRecord(key);
  if (result.available) {
    const record = result.record;
    touched = record?.touched ?? {};
    replaceMemory(record);
    if (record && hasContent(record)) storeValue(key, JSON.stringify(record));
    else if (record) removeStoredValue(key);
  }
  setSensitiveAccountBinding(binding);
}

/**
 * Drop all sensitive in-memory state and, by default, the active account's
 * persisted draft. Used for logout, invalid sessions and identity changes.
 */
function resetSensitiveAccountState(deletePersisted: boolean, notifyOtherTabs: boolean) {
  invalidateSensitiveStateLeases();
  clearSensitiveAccountBinding();
  const previous = active;
  active = undefined;
  touched = {};
  replaceMemory();
  if (notifyOtherTabs) signalAccountChange();
  if (deletePersisted && previous) removeStoredValue(previous.key);
  void clearLegacyBrowserContainers();
}

function resetSensitiveAccountStateFromAnotherContext() {
  active = undefined;
  touched = {};
  replaceMemory();
  void clearLegacyBrowserContainers();
}

registerSensitiveStateResetter(resetSensitiveAccountStateFromAnotherContext);

export function clearSensitiveAccountState(deletePersisted = true) {
  resetSensitiveAccountState(deletePersisted, true);
}

/**
 * Cleanup on the sign-in route. A receiving tab has already reset `active`,
 * so it must not echo the signal. A locally discovered session loss still
 * has an active account and must notify the other tabs.
 */
export function clearSensitiveAccountStateForSignIn() {
  resetSensitiveAccountState(true, active !== undefined);
}

/** Delete records written before account scoping existed. */
export function purgeLegacySensitiveStorage() {
  for (const key of LEGACY_LOCAL_KEYS) removeStoredValue(key);
  try {
    if (typeof sessionStorage !== "undefined") for (const key of LEGACY_LOCAL_KEYS) sessionStorage.removeItem(key);
  } catch {
    // Unavailable in privacy mode.
  }
  const stored = storedValue("anastro.ui");
  if (!stored.available || !stored.value) return;
  try {
    const raw = stored.value;
    const value = JSON.parse(raw) as { state?: Record<string, unknown> };
    if (!value.state || !("drafts" in value.state)) return;
    delete value.state.drafts;
    storeValue("anastro.ui", JSON.stringify(value));
  } catch {
    // A malformed preference record will be replaced by Zustand later.
  }
}

/**
 * Older clients never used these containers legitimately. Remove any
 * abandoned attachment blobs, uploads, caches and service workers.
 */
export async function clearLegacyBrowserContainers() {
  const jobs: Promise<unknown>[] = [];
  if (typeof navigator !== "undefined" && "serviceWorker" in navigator)
    jobs.push(navigator.serviceWorker.getRegistrations().then((all) => Promise.all(all.map((registration) => registration.unregister()))));
  if (typeof caches !== "undefined") jobs.push(caches.keys().then((keys) => Promise.all(keys.map((key) => caches.delete(key)))));
  if (typeof indexedDB !== "undefined") {
    for (const name of LEGACY_DATABASES)
      jobs.push(
        new Promise<void>((resolve) => {
          const request = indexedDB.deleteDatabase(name);
          request.onsuccess = request.onerror = request.onblocked = () => resolve();
        }),
      );
  }
  await Promise.allSettled(jobs);
}

export function installAccountChangeBroadcastChannel() {
  if (accountChangeChannel || typeof BroadcastChannel === "undefined") return () => {};
  try {
    const channel = new BroadcastChannel(ACCOUNT_CHANGE_CHANNEL);
    channel.addEventListener("message", (event) => receiveAccountChange(event.data));
    accountChangeChannel = channel;
    return () => {
      if (accountChangeChannel !== channel) return;
      channel.close();
      accountChangeChannel = undefined;
    };
  } catch {
    accountChangeChannel = undefined;
    return () => {};
  }
}

if (typeof window !== "undefined") {
  purgeLegacySensitiveStorage();
  void clearLegacyBrowserContainers();
  window.addEventListener("storage", (event) => {
    const local = storage();
    if (event.storageArea && local && event.storageArea !== local) return;
    if (event.key === ACCOUNT_CHANGE_SIGNAL_KEY) {
      parseAccountChange(event.newValue);
      return;
    }
    if (!active) return;
    if (event.key !== null && event.key !== active.key) return;
    if (event.key === null || event.newValue === null) {
      resetSensitiveAccountState(false, false);
      notifySensitiveAccountInvalidated();
      return;
    }
    const record = parseRecord(event.newValue);
    if (!record) {
      resetSensitiveAccountState(true, false);
      notifySensitiveAccountInvalidated();
      return;
    }
    touched = record.touched;
    replaceMemory(record);
  });
  installAccountChangeBroadcastChannel();
}
