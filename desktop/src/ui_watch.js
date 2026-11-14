// The cluster's UI, through the app's local proxy, tells the app once it has
// rendered, or why it didn't, so the window never sits blank (src/cluster.rs
// waits for one or the other). It navigates to anastro-app://, which the app
// intercepts: that works where the page may call no app command.
(() => {
  if (location.protocol !== "http:") return; // the app's own pages are tauri://
  const tell = (what, why) => {
    location.href = "anastro-app://" + what + (why ? "?" + encodeURIComponent(why) : "");
  };
  let ready = false;
  let failed = false;
  const fail = (why) => {
    if (ready || failed) return;
    failed = true;
    tell("failed", why);
  };
  const rendered = () => {
    const root = document.getElementById("root");
    if (!ready && root && root.childElementCount > 0) {
      ready = true;
      tell("ready");
    }
    return ready;
  };
  // A script that throws or doesn't load before the UI renders; not an image.
  addEventListener(
    "error",
    (e) => {
      const tag = e.target && e.target.tagName;
      if (e instanceof ErrorEvent) fail(e.message || "a script failed");
      else if (tag === "SCRIPT" || tag === "LINK") fail(`couldn't load ${e.target.src || e.target.href}`);
    },
    true,
  );
  addEventListener("unhandledrejection", (e) => fail(String((e.reason && e.reason.message) || e.reason)));
  const start = () => {
    if (rendered()) return;
    new MutationObserver(rendered).observe(document.documentElement, { childList: true, subtree: true });
  };
  if (document.readyState === "loading") addEventListener("DOMContentLoaded", start);
  else start();
  // A page that isn't the UI at all (the proxy's own, saying why): its words.
  addEventListener("load", () =>
    setTimeout(() => {
      if (!rendered() && !document.getElementById("root")) {
        fail((document.body && document.body.innerText.trim().slice(0, 300)) || document.title || "an empty page");
      }
    }, 3000),
  );
})();
