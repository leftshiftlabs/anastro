// releases.anastro.dev: each release's signed manifest per architecture,
// https://releases.anastro.dev/<tag>/<arch>/manifest.json and its .sig, read
// from the GitHub release's "<arch>-manifest.json" assets. The manifest lists
// every upgrade file's GitHub URL and SHA-256 under the project's signature;
// nodes download the files from GitHub themselves. Nothing here is trusted:
// anastroctl checks the project's signature, and nodes check your operator's.

const REPOSITORY = "leftshiftlabs/anastro";
const TAG = /^v(0|[1-9]\d{0,2})\.(0|[1-9]\d{0,2})\.(0|[1-9]\d{0,2})$/;
const ARCHITECTURES = new Set(["x86_64", "aarch64"]);
const FILES = new Set(["manifest.json", "manifest.json.sig"]);
const PASSED_HEADERS = ["content-length", "etag", "last-modified"];

type Fetch = (input: string, init: RequestInit) => Promise<Response>;

export async function handle(request: Request, upstream: Fetch = fetch): Promise<Response> {
  if (request.method !== "GET" && request.method !== "HEAD") {
    return new Response("method not allowed\n", { status: 405, headers: { allow: "GET, HEAD" } });
  }
  const { pathname } = new URL(request.url);
  if (pathname === "/") {
    return Response.redirect(`https://github.com/${REPOSITORY}/releases`, 302);
  }
  const parts = pathname.split("/").slice(1);
  if (parts.length !== 3) return notFound();
  const [tag, arch, file] = parts;
  if (!TAG.test(tag) || !ARCHITECTURES.has(arch) || !FILES.has(file)) return notFound();

  const response = await upstream(
    `https://github.com/${REPOSITORY}/releases/download/${tag}/${arch}-${file}`,
    { method: request.method, redirect: "follow" },
  );
  if (response.status === 404) return notFound();
  if (!response.ok) {
    return new Response(`GitHub answered ${response.status}\n`, { status: 502 });
  }
  const headers = new Headers({
    "content-type": "application/octet-stream",
    "cache-control": "public, max-age=300, no-transform",
  });
  for (const name of PASSED_HEADERS) {
    const value = response.headers.get(name);
    if (value) headers.set(name, value);
  }
  return new Response(request.method === "HEAD" ? null : response.body, { status: 200, headers });
}

function notFound(): Response {
  return new Response("not found\n", { status: 404 });
}

export default { fetch: (request: Request) => handle(request) };
