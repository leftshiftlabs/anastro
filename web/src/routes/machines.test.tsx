import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import { fakeApi, machine, renderApp, signedIn, thread } from "@/test/fake-api";

const attached = machine();
const scratch = machine({
  id: "m2",
  name: "scratch",
  state: "stopped",
  desired_state: "stopped",
  thread: null,
  node: "cp2",
  created_by: { kind: "user", id: "u1" },
});
const other = machine({ id: "m3", name: "elsewhere", project: "p2", thread: null, owner: "u9" });

beforeEach(() => {
  vi.stubGlobal("confirm", () => true);
});

function setup() {
  return fakeApi({
    ...signedIn,
    "GET /v1/machines": [attached, scratch, other],
    "GET /v1/threads": [thread().thread],
    "POST /v1/machines/:id/spin-down": { ...attached, desired_state: "stopped" },
    "POST /v1/machines/:id/resume": { ...scratch, desired_state: "running", state: "pending" },
    "POST /v1/machines/:id/attach": { ...scratch, thread: "t1" },
    "DELETE /v1/machines/:id": { ...scratch, desired_state: "destroyed" },
    "POST /v1/machines": machine({ id: "m4", name: "fresh", thread: null }),
  });
}

test("lists the org's machines with state, host, thread, owner and creator", async () => {
  setup();
  renderApp("/machines");
  const row = await screen.findByTestId("machine-auth-repro");
  expect(within(row).getByText("running on cp1")).toBeInTheDocument();
  expect(within(row).getByRole("link", { name: "t1" })).toHaveAttribute("href", "/projects/p1/threads/t1");
  expect(within(row).getByText(/thread t1/)).toBeInTheDocument();
  expect(within(row).getByText("1h 05m")).toBeInTheDocument();
  const s = screen.getByTestId("machine-scratch");
  expect(within(s).getByText("stopped")).toBeInTheDocument();
  expect(await within(s).findAllByText("frank")).toHaveLength(2);
  // Another org's project isn't this org's.
  expect(screen.queryByTestId("machine-elsewhere")).not.toBeInTheDocument();
});

test("filters by attachment and creator", async () => {
  const api = setup();
  renderApp("/machines");
  await screen.findByTestId("machine-auth-repro");
  fireEvent.change(screen.getByRole("combobox", { name: "Attached" }), { target: { value: "false" } });
  await waitFor(() => expect(api.calls.some((c) => c.path === "/v1/machines" && c.query.get("attached") === "false")).toBe(true));
  fireEvent.change(screen.getByRole("combobox", { name: "Created by" }), { target: { value: "direct" } });
  await waitFor(() => expect(screen.queryByTestId("machine-auth-repro")).not.toBeInTheDocument());
  expect(screen.getByTestId("machine-scratch")).toBeInTheDocument();
});

test("spins down, resumes, attaches and destroys", async () => {
  const api = setup();
  renderApp("/machines?project=p1");
  const row = await screen.findByTestId("machine-auth-repro");
  fireEvent.click(within(row).getByRole("button", { name: /Spin down/ }));
  await waitFor(() => expect(api.find("POST", "/v1/machines/m1/spin-down")).toHaveLength(1));

  const s = screen.getByTestId("machine-scratch");
  expect(within(s).getByRole("button", { name: /Terminal/ })).toBeDisabled();
  fireEvent.click(within(s).getByRole("button", { name: /Resume/ }));
  await waitFor(() => expect(api.find("POST", "/v1/machines/m2/resume")).toHaveLength(1));

  fireEvent.click(within(s).getByRole("button", { name: "Attach…" }));
  const pick = await within(s).findByRole("combobox", { name: "Attach scratch to a thread" });
  await within(pick).findByRole("option", { name: "Fix flaky auth test" });
  fireEvent.change(pick, { target: { value: "t1" } });
  await waitFor(() => expect(api.find("POST", "/v1/machines/m2/attach")).toHaveLength(1));
  expect(api.find("POST", "/v1/machines/m2/attach")[0].body).toEqual({ thread: "t1", force: false });

  fireEvent.click(within(s).getByRole("button", { name: /Destroy/ }));
  await waitFor(() => expect(api.find("DELETE", "/v1/machines/m2")).toHaveLength(1));
});

test("creates a machine in the project", async () => {
  const api = setup();
  renderApp("/machines?project=p1");
  fireEvent.click(await screen.findByRole("button", { name: /New machine/ }));
  fireEvent.change(screen.getByRole("textbox", { name: "Machine name" }), { target: { value: "fresh" } });
  fireEvent.click(screen.getByRole("button", { name: "Create" }));
  await waitFor(() => expect(api.find("POST", "/v1/machines")).toHaveLength(1));
  expect(api.find("POST", "/v1/machines")[0].body).toEqual({ project: "p1", name: "fresh" });
});

test("a failed action says why", async () => {
  fakeApi({
    ...signedIn,
    "GET /v1/machines": [attached],
    "POST /v1/machines/:id/spin-down": () =>
      new Response(JSON.stringify({ title: "Conflict", status: 409, detail: "a bash call is running" }), {
        status: 409,
        headers: { "content-type": "application/problem+json" },
      }),
  });
  renderApp("/machines");
  fireEvent.click(await screen.findByRole("button", { name: /Spin down/ }));
  expect(await screen.findByRole("alert")).toHaveTextContent("spin-down auth-repro: a bash call is running");
});
