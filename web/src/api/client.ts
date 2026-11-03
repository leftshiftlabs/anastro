import createClient from "openapi-fetch";
import type { paths } from "./cluster";

// Same-origin with apid (§15.1); in dev, Vite proxies to it.
export const api = createClient<paths>({
  baseUrl: window.location.origin,
  fetch: (req) => globalThis.fetch(req),
});
