/**
 * The desktop app (desktop/), when the UI runs in it: native notifications,
 * the count of threads waiting on you on its icon and in the menu bar, and
 * `anastro://` links. In a browser, `desktop` is null.
 */
import type { components } from "@/api/cluster";
import type { GithubApp } from "@/api/types";

type Invoke = (cmd: string, args?: Record<string, unknown>) => Promise<unknown>;

const internals = (globalThis as { __TAURI_INTERNALS__?: { invoke: Invoke } }).__TAURI_INTERNALS__;

export const desktop = internals
  ? {
      /** Submit the manifest in the system browser and finish its loopback callback. */
      createGithubApp(request: components["schemas"]["AppManifestRequest"]) {
        return internals.invoke("create_github_app", { request }) as Promise<GithubApp>;
      },
      /**
       * Start a provider's sign-in (GitHub, a connector's authorization
       * server) that ends at an `anastro://` link: on macOS and iOS in an
       * authentication session only this app receives the link from, else
       * in the system browser (§11.5).
       */
      openAuth(url: string) {
        void internals.invoke("open_auth", { url }).catch(() => {});
      },
      /** Open a link in the system browser: the app's window doesn't open new ones. */
      openExternal(url: string) {
        void internals.invoke("open_external", { url }).catch(() => {});
      },
      /** A system notification; clicking it shows the app at `path`. */
      notify(title: string, body: string, path?: string) {
        void internals.invoke("notify", { title, body, path }).catch(() => {});
      },
      /** How many threads wait on you, for the app's icon and the menu bar. */
      setWaiting(count: number) {
        void internals.invoke("set_waiting", { count }).catch(() => {});
      },
      /** Refresh live data after the phone restores its cluster connection. */
      onReconnect(refresh: () => void): () => void {
        window.addEventListener("anastro:reconnected", refresh);
        return () => window.removeEventListener("anastro:reconnected", refresh);
      },
      /** Where the UI is, for the app to open there next time. */
      rememberPath(path: string) {
        void internals.invoke("remember_path", { path }).catch(() => {});
      },
      /** Calls `go` with each page a link or notification opens, now and as they come. */
      onLink(go: (path: string) => void): () => void {
        const take = () =>
          void internals.invoke("take_link").then(
            (path) => typeof path === "string" && go(path),
            () => {},
          );
        window.addEventListener("anastro:link", take);
        take();
        return () => window.removeEventListener("anastro:link", take);
      },
    }
  : null;


