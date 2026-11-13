import { spawn, type ChildProcess } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { createServer, type Server } from "node:http";
import { homedir, tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { target } from "./browser";
import { isNavigationUrl, navigationUrl } from "./browser-url";
import { Cdp, keyOf, Page, renderTree, type AxNode, type Socket } from "./cdp";
import { previewHtml } from "./html";

describe("renderTree", () => {
  it("writes elements with refs, text once, and leaves out what only groups", () => {
    const nodes: AxNode[] = [
      { nodeId: "1", role: { value: "RootWebArea" }, name: { value: "Shop" }, childIds: ["2"], backendDOMNodeId: 1 },
      { nodeId: "2", role: { value: "generic" }, childIds: ["3", "5", "7", "9"], backendDOMNodeId: 2 },
      {
        nodeId: "3",
        role: { value: "heading" },
        name: { value: "Cart" },
        properties: [{ name: "level", value: { value: 1 } }],
        childIds: ["4"],
        backendDOMNodeId: 3,
      },
      { nodeId: "4", role: { value: "StaticText" }, name: { value: "Cart" } },
      {
        nodeId: "5",
        role: { value: "textbox" },
        name: { value: "Coupon" },
        value: { value: "SAVE10" },
        properties: [{ name: "focused", value: { value: true } }],
        childIds: ["6"],
        backendDOMNodeId: 5,
      },
      { nodeId: "6", ignored: true, role: { value: "none" }, childIds: [] },
      { nodeId: "7", role: { value: "StaticText" }, name: { value: "Two items, $40" } },
      {
        nodeId: "9",
        role: { value: "button" },
        name: { value: "Check out" },
        properties: [{ name: "disabled", value: { value: true } }],
        childIds: ["10"],
        backendDOMNodeId: 9,
      },
      { nodeId: "10", role: { value: "StaticText" }, name: { value: "Check out" } },
    ];
    const { text, refs } = renderTree(nodes);
    expect(text).toBe(
      [
        '- heading "Cart" [level=1] [ref=e1]',
        '- textbox "Coupon" [focused] [ref=e2]: SAVE10',
        '- text: "Two items, $40"',
        '- button "Check out" [disabled] [ref=e3]',
      ].join("\n"),
    );
    expect([...refs]).toEqual([
      ["e1", 3],
      ["e2", 5],
      ["e3", 9],
    ]);
  });

  it("cuts a page that's too big, saying so", () => {
    const nodes: AxNode[] = [{ nodeId: "0", role: { value: "RootWebArea" }, childIds: [] }];
    for (let i = 1; i <= 2000; i++) {
      nodes[0]!.childIds!.push(String(i));
      nodes.push({ nodeId: String(i), role: { value: "link" }, name: { value: `Item number ${i}` }, backendDOMNodeId: i });
    }
    const { text } = renderTree(nodes);
    expect(text.length).toBeLessThan(21_000);
    expect(text).toMatch(/the rest of the page is cut/);
  });
});

describe("target", () => {
  it("makes URLs of ports, bare hosts and URLs", () => {
    expect(target({ port: 5173 })).toBe("http://localhost:5173/");
    expect(target({ port: 3000, url: "/login" })).toBe("http://localhost:3000/login");
    expect(target({ url: "localhost:8080/x" })).toBe("http://localhost:8080/x");
    expect(target({ url: "127.0.0.1:8080" })).toBe("http://127.0.0.1:8080/");
    expect(target({ url: "example.com" })).toBe("https://example.com/");
    expect(target({ url: "example.com:8443/docs" })).toBe("https://example.com:8443/docs");
    expect(target({ url: "http://localhost:4000/" })).toBe("http://localhost:4000/");
    expect(target({})).toBeUndefined();
  });

  it("rejects unsafe and obfuscated schemes", () => {
    for (const url of [
      "javascript:alert(1)",
      "JaVaScRiPt:alert(1)",
      "java\tscript:alert(1)",
      "file:///root/.env",
      "data:text/html,secret",
      "blob:https://example.com/id",
      "about:blank",
      "chrome://settings",
      "devtools://devtools/bundled/inspector.html",
      "view-source:https://example.com",
      "//example.com",
    ]) {
      expect(() => target({ url }), url).toThrow(/only http:\/\/ and https:\/\//);
    }
  });
});

describe("navigationUrl", () => {
  it("uses the browser's parser and allows only HTTP(S)", () => {
    expect(navigationUrl("HTTPS://Example.COM/path?q=1")).toBe("https://example.com/path?q=1");
    expect(navigationUrl("about:blank", true)).toBe("about:blank");
    expect(isNavigationUrl("http://localhost:3000/")).toBe(true);
    expect(isNavigationUrl("file:///etc/passwd")).toBe(false);
    expect(isNavigationUrl("java\nscript:alert(1)")).toBe(false);
  });
});

describe("keyOf", () => {
  it("knows named keys and characters", () => {
    expect(keyOf("Enter")).toMatchObject({ key: "Enter", keyCode: 13, text: "\r" });
    expect(keyOf("a")).toMatchObject({ key: "a", code: "KeyA", keyCode: 65, text: "a" });
    expect(keyOf("7")).toMatchObject({ code: "Digit7" });
    expect(keyOf("F5")).toMatchObject({ keyCode: 116 });
    expect(keyOf("Nope")).toBeUndefined();
  });
});

/** A headless Chromium on this computer, if there's one: ANASTRO_TEST_CHROME, or Playwright's. */
function chrome(): string | undefined {
  if (process.env.ANASTRO_TEST_CHROME) return process.env.ANASTRO_TEST_CHROME;
  const cache = process.platform === "darwin" ? join(homedir(), "Library/Caches/ms-playwright") : join(homedir(), ".cache/ms-playwright");
  if (!existsSync(cache)) return undefined;
  for (const dir of readdirSync(cache).filter((d) => d.startsWith("chromium_headless_shell-")).sort().reverse()) {
    for (const sub of readdirSync(join(cache, dir))) {
      const bin = join(cache, dir, sub, "chrome-headless-shell");
      if (existsSync(bin)) return bin;
    }
  }
  return undefined;
}

const bin = chrome();

describe.skipIf(!bin)("a page in a real browser", () => {
  let proc: ChildProcess;
  let profile: string;
  let cdp: Cdp;
  let page: Page;
  let server: Server;
  let origin: string;
  let secret: string;

  beforeAll(async () => {
    profile = mkdtempSync(join(tmpdir(), "anastro-cdp-"));
    secret = join(profile, "secret.txt");
    writeFileSync(secret, "delivered-secret-value");
    const html = `<title>Sign up</title><h1>Sign up</h1>
      <label>Name <input id=name value=old></label>
      <label>Plan <select id=plan><option value=free>Free</option><option value=pro>Pro</option></select></label>
      <button onclick="document.title = document.getElementById('name').value + ' on ' + document.getElementById('plan').value; console.error('signed up')">Join</button>
      <a href="#done">Done</a>
      <a href="javascript:globalThis.pwned = true">Unsafe script</a>
      <a href="file://${secret}">Unsafe file</a>
      <button onclick="window.open('file://${secret}')">Unsafe file popup</button>
      <button onclick="window.open('javascript:opener.pwned = true')">Unsafe script popup</button>
      <button onclick="Object.getPrototypeOf(window).open.call(window, 'javascript:opener.pwned = true')">Unsafe prototype popup</button>
      <button onclick="window.open('/popup')">Safe popup</button>`;
    server = createServer((req, res) => {
      if (req.url === "/redirect-file") {
        res.writeHead(302, { location: `file://${secret}` }).end();
      } else if (req.url === "/redirect-data") {
        res.writeHead(302, { location: "data:text/html,<script>globalThis.pwned=true</script>" }).end();
      } else if (req.url === "/redirect-safe") {
        res.writeHead(302, { location: "/fixture" }).end();
      } else {
        res.writeHead(200, { "content-type": "text/html" }).end(html);
      }
    });
    await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
    const address = server.address();
    if (!address || typeof address === "string") throw new Error("test server has no TCP address");
    origin = `http://127.0.0.1:${address.port}`;
    // As the guest agent starts it (crates/guest/src/browser.rs).
    proc = spawn(bin!, ["--headless=new", "--remote-debugging-port=0", `--user-data-dir=${profile}`, "--window-size=800,600", "about:blank"], {
      stdio: "ignore",
    });
    let port = "";
    let path = "";
    for (let i = 0; i < 200 && !path; i++) {
      await new Promise((r) => setTimeout(r, 50));
      const lines = existsSync(join(profile, "DevToolsActivePort")) ? readFileSync(join(profile, "DevToolsActivePort"), "utf8").split("\n") : [];
      [port = "", path = ""] = lines;
    }
    const ws = new WebSocket(`ws://127.0.0.1:${port}${path}`);
    await new Promise((resolve, reject) => (ws.addEventListener("open", resolve), ws.addEventListener("error", reject)));
    cdp = new Cdp(ws as unknown as Socket);
    page = await Page.attach(cdp);
  }, 30_000);

  afterAll(() => {
    cdp?.close();
    proc?.kill();
    server?.close();
    rmSync(profile, { recursive: true, force: true, maxRetries: 5 });
  });

  it("previews HTML with a screenshot and console without navigating the existing page", async () => {
    await page.navigate(`${origin}/fixture`);
    const original = await page.status();
    const result = await previewHtml(cdp, `<select aria-label="View"><option>Board</option><option>Layers</option></select><script>console.log('ready'); throw new Error('preview error')</script>`, 360);
    expect(result.data.startsWith("iVBOR")).toBe(true);
    expect(result.logs.join("\n")).toContain("ready");
    expect(result.logs.join("\n")).toContain("preview error");
    expect(result.contentHeight).toBeGreaterThan(0);
    expect(result.contentHeight).toBeLessThan(200);
    const tall = await previewHtml(cdp, '<div style="height:900px">Tall page</div>', 360);
    expect(tall.contentHeight).toBe(900);
    expect(await page.status()).toEqual(original);
    const { targetInfos } = await cdp.send<{ targetInfos: { type: string }[] }>("Target.getTargets");
    expect(targetInfos.filter((t) => t.type === "page")).toHaveLength(1);
  });

  it("reads the page, types, chooses, clicks and sees what it logged", async () => {
    expect(await page.navigate(`${origin}/fixture`)).toEqual({});
    const tree = await page.snapshot();
    expect(tree).toContain('- heading "Sign up" [level=1]');
    const ref = (line: RegExp) => tree.split("\n").find((l) => line.test(l))?.match(/\[ref=(e\d+)\]/)?.[1];
    const name = ref(/textbox "Name"/)!;
    const plan = ref(/combobox "Plan"/)!;
    const join = ref(/button "Join"/)!;
    expect(tree).toMatch(/textbox "Name".*: old/);

    await page.type(name, "Ada", true);
    expect(await page.select(plan, ["Pro"])).toEqual(["pro"]);
    const p = await page.center(join);
    await page.click(p.x, p.y);
    await page.cdp.wait((e) => e.method === "Runtime.consoleAPICalled", 2_000);
    expect((await page.status()).title).toBe("Ada on pro");
    expect(page.log).toContainEqual({ kind: "console", level: "error", text: "signed up" });

    await page.press("Tab");
    expect((await page.evaluate("document.activeElement.textContent")).value).toBe("Done");
    expect((await page.evaluate("Promise.reject(new Error('nope'))")).error).toMatch(/nope/);

    // A dialog the page waits on, and its answer.
    await page.evaluate("setTimeout(() => { document.title = confirm('Sure?') ? 'yes' : 'no' })");
    await page.cdp.wait((e) => e.method === "Page.javascriptDialogOpening", 2_000);
    expect(page.dialog).toEqual({ type: "confirm", message: "Sure?" });
    await page.send("Page.handleJavaScriptDialog", { accept: true });
    await page.cdp.wait((e) => e.method === "Page.javascriptDialogClosed", 2_000);
    expect(page.dialog).toBeUndefined();
    expect((await page.evaluate("document.title")).value).toBe("yes");

    // A navigation leaves the old refs behind.
    await page.navigate(`${origin}/next`);
    expect(() => page.node(join)).toThrow(/take a new browser_snapshot/);
  }, 30_000);

  it("blocks script, local-file, redirect and popup navigation", async () => {
    await page.navigate(`${origin}/fixture`);
    await page.evaluate("globalThis.pwned = false");

    for (const url of ["javascript:globalThis.pwned = true", `file://${secret}`, "data:text/html,pwned", "blob:https://example.com/id"])
      await expect(page.navigate(url), url).rejects.toThrow(/only http:\/\/ and https:\/\//);
    expect((await page.evaluate("globalThis.pwned")).value).toBe(false);
    expect((await page.status()).url).toBe(`${origin}/fixture`);

    const tree = await page.snapshot();
    const ref = (name: string) => tree.split("\n").find((line) => line.includes(`\"${name}\"`))?.match(/\[ref=(e\d+)\]/)?.[1];
    for (const name of ["Unsafe script", "Unsafe file"]) {
      const point = await page.center(ref(name)!);
      await expect(page.click(point.x, point.y), name).rejects.toThrow(/only http:\/\/ and https:\/\//);
    }
    for (const name of ["Unsafe file popup", "Unsafe script popup", "Unsafe prototype popup"]) {
      const popup = await page.center(ref(name)!);
      await page.click(popup.x, popup.y);
    }
    await new Promise((resolve) => setTimeout(resolve, 100));
    expect((await page.evaluate("globalThis.pwned")).value).toBe(false);
    expect((await page.status()).url).toBe(`${origin}/fixture`);
    let { targetInfos } = await cdp.send<{ targetInfos: { type: string; url: string }[] }>("Target.getTargets");
    expect(targetInfos.filter((target) => target.type === "page").map((target) => target.url)).not.toContain(`file://${secret}`);

    const safePopup = await page.center(ref("Safe popup")!);
    await page.click(safePopup.x, safePopup.y);
    await new Promise((resolve) => setTimeout(resolve, 100));
    ({ targetInfos } = await cdp.send<{ targetInfos: { type: string; url: string }[] }>("Target.getTargets"));
    expect(targetInfos.some((target) => target.type === "page" && target.url === `${origin}/popup`)).toBe(true);

    for (const path of ["/redirect-file", "/redirect-data"]) {
      expect(await page.navigate(`${origin}${path}`, 2_000)).toEqual({ error: "blocked an unsafe server redirect" });
      expect((await page.status()).url).not.toMatch(/^(?:file|data|javascript|blob):/);
      expect(await page.snapshot()).not.toContain("delivered-secret-value");
    }
    expect(await page.navigate(`${origin}/redirect-safe`)).toEqual({});
    expect((await page.status()).url).toBe(`${origin}/fixture`);
  }, 30_000);
});
