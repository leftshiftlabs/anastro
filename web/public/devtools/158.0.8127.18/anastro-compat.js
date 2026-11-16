// Written by scripts/vendor-devtools-frontend.mjs, and run before DevTools.
// DevTools without a host keeps its settings in localStorage, all of it its own: here it gets the keys under
// "devtools:" (which the app clears at sign-out) and leaves the app's alone.
(() => {
  const PREFIX = "devtools:";
  let real;
  try {
    real = window.localStorage;
  } catch {
    return;
  }
  const keys = () => {
    const out = [];
    for (let i = 0; i < real.length; i++) {
      const k = real.key(i);
      if (k && k.startsWith(PREFIX)) out.push(k.slice(PREFIX.length));
    }
    return out;
  };
  const scoped = {
    getItem: (k) => real.getItem(PREFIX + k),
    setItem: (k, v) => real.setItem(PREFIX + k, String(v)),
    removeItem: (k) => real.removeItem(PREFIX + k),
    clear: () => keys().forEach((k) => real.removeItem(PREFIX + k)),
    key: (i) => keys()[i] ?? null,
    get length() {
      return keys().length;
    },
  };
  const proxy = new Proxy(scoped, {
    get: (t, p) => (typeof p === "string" && !(p in t) ? (real.getItem(PREFIX + p) ?? undefined) : Reflect.get(t, p)),
    set: (_, p, v) => (real.setItem(PREFIX + String(p), String(v)), true),
    deleteProperty: (_, p) => (real.removeItem(PREFIX + String(p)), true),
    has: (t, p) => p in t || real.getItem(PREFIX + String(p)) !== null,
    ownKeys: () => keys(),
    getOwnPropertyDescriptor: (_, p) => {
      const value = typeof p === "string" ? real.getItem(PREFIX + p) : null;
      return value === null ? undefined : { value, writable: true, enumerable: true, configurable: true };
    },
  });
  Object.defineProperty(window, "localStorage", { value: proxy, configurable: true });
})();
// WebKit (the Mac and iPhone apps) has no :host-context(): a rule with one is refused whole, and CodeMirror's style
// modules stop at the first refusal. Such a rule goes in without those selectors (or as an empty one, to keep the
// indices CodeMirror counts on).
(() => {
  const insertRule = CSSStyleSheet.prototype.insertRule;
  const withoutHostContext = (rule) => {
    let depth = 0;
    let start = 0;
    const selectors = [];
    for (let i = 0; i < rule.length; i++) {
      const c = rule[i];
      if (c === "(") depth++;
      else if (c === ")") depth--;
      else if (depth === 0 && c === ",") (selectors.push(rule.slice(start, i)), (start = i + 1));
      else if (depth === 0 && c === "{") {
        selectors.push(rule.slice(start, i));
        const kept = selectors.filter((s) => !s.includes(":host-context("));
        return kept.length ? kept.join(",") + rule.slice(i) : null;
      }
    }
    return null;
  };
  CSSStyleSheet.prototype.insertRule = function (rule, index) {
    try {
      return insertRule.call(this, rule, index);
    } catch (e) {
      if (e?.name !== "SyntaxError" || !String(rule).includes(":host-context(")) throw e;
      try {
        return insertRule.call(this, withoutHostContext(String(rule)) ?? "@media not all {}", index);
      } catch {
        return insertRule.call(this, "@media not all {}", index);
      }
    }
  };
})();
// Nor ShadowRoot.getSelection(), which Chromium has.
if (window.ShadowRoot && !ShadowRoot.prototype.getSelection) {
  ShadowRoot.prototype.getSelection = function () {
    return document.getSelection();
  };
}
// Nor requestIdleCallback.
if (!window.requestIdleCallback) {
  window.requestIdleCallback = (fn, opts) => {
    const start = Date.now();
    return setTimeout(() => fn({ didTimeout: false, timeRemaining: () => Math.max(0, 50 - (Date.now() - start)) }), Math.min(opts?.timeout ?? 1, 1));
  };
  window.cancelIdleCallback = (id) => clearTimeout(id);
}
