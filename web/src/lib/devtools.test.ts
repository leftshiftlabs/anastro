import { afterEach, expect, test } from "vitest";
import { clearSensitiveAccountBinding, resetSensitiveUiState, setSensitiveAccountBinding } from "./account-generation";
import { clearDevtoolsStorage, devtoolsUrl, setDevtoolsTheme } from "./devtools";
import { DEVTOOLS_FRONTEND } from "./devtools-frontend";

const at = (href: string) => new URL(href) as unknown as Location;

afterEach(() => clearSensitiveAccountBinding());

test("DevTools connects to the page's own socket, wss behind https", () => {
  const url = new URL(devtoolsUrl("m1", "0B1C2D3E4F5A6B7C8D9E0F1A2B3C4D5E", at("https://anastro.example:8443/x")), "https://anastro.example");
  expect(url.pathname).toBe(DEVTOOLS_FRONTEND);
  expect(url.searchParams.get("wss")).toBe("anastro.example:8443/v1/machines/m1/browser/pages/0B1C2D3E4F5A6B7C8D9E0F1A2B3C4D5E");
  expect(url.searchParams.has("ws")).toBe(false);
  const plain = new URL(devtoolsUrl("m1", "AB", at("http://127.0.0.1:7480/")), "http://127.0.0.1:7480");
  expect(plain.searchParams.get("ws")).toBe("127.0.0.1:7480/v1/machines/m1/browser/pages/AB");
});

test("its socket carries the account binding, as the browser's does", () => {
  setSensitiveAccountBinding("session:abc");
  const url = new URL(devtoolsUrl("m1", "AB", at("https://a.example/")), "https://a.example");
  const socket = new URL(`wss://${url.searchParams.get("wss")}`);
  expect(socket.pathname).toBe("/v1/machines/m1/browser/pages/AB");
  expect(socket.searchParams.get("anastro_account_binding")).toBe("session:abc");
});

test("its settings are its own, follow the app's theme and go at sign-out", () => {
  localStorage.setItem("anastro.ui", "{}");
  setDevtoolsTheme("dark");
  expect(localStorage.getItem("devtools:ui-theme")).toBe('"dark"');
  setDevtoolsTheme("light");
  expect(localStorage.getItem("devtools:ui-theme")).toBe('"default"');
  localStorage.setItem("devtools:consoleHistory", '["secret"]');
  resetSensitiveUiState();
  expect(localStorage.getItem("devtools:consoleHistory")).toBeNull();
  expect(localStorage.getItem("devtools:ui-theme")).toBeNull();
  expect(localStorage.getItem("anastro.ui")).toBe("{}");
  clearDevtoolsStorage();
});
