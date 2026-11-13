import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { expect, test } from "vitest";
import { useUi } from "@/lib/store";
import { choose, fakeApi, machine, renderApp, signedIn, thread } from "@/test/fake-api";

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


/** Open the New machine dialog once the org's projects are in. */
async function openNew() {
  const button = await screen.findByRole("button", { name: /New machine/ });
  await waitFor(() => expect(button).toBeEnabled());
  fireEvent.click(button);
}

function setup(extra: Record<string, unknown> = {}) {
  return fakeApi({
    ...signedIn,
    "GET /v1/machines": [attached, scratch, other],
    "GET /v1/projects/:project/machine-defaults": { environment: null, capabilities: null },
    "GET /v1/threads": [thread().thread],
    "POST /v1/machines/:id/spin-down": { ...attached, desired_state: "stopped" },
    "POST /v1/machines/:id/resume": { ...scratch, desired_state: "running", state: "pending" },
    "POST /v1/machines/:id/attach": { ...scratch, thread: "t1" },
    "DELETE /v1/machines/:id": { ...scratch, desired_state: "destroyed" },
    "POST /v1/machines": machine({ id: "m4", name: "fresh", thread: null }),
    "GET /v1/machines/:id": machine({ id: "m4", name: "fresh", thread: null }),
    ...extra,
  });
}

test("lists the org's machines with state, host, resources, thread, owner and creator", async () => {
  setup();
  renderApp("/machines");
  const row = await screen.findByTestId("machine-auth-repro");
  expect(within(row).getByText("running on cp1")).toBeInTheDocument();
  expect(within(row).getByRole("link", { name: "t1" })).toHaveAttribute("href", "/projects/p1/threads/t1");
  expect(within(row).getByText(/thread t1/)).toBeInTheDocument();
  expect(within(row).getByText("1h 05m")).toBeInTheDocument();
  expect(within(row).getByText("2 CPU · 4 GiB · 20 GiB")).toBeInTheDocument();
  const s = screen.getByTestId("machine-scratch");
  expect(within(s).getByText("stopped")).toBeInTheDocument();
  expect(await within(s).findAllByText("frank")).toHaveLength(2);
  // Another org's project isn't this org's.
  expect(screen.queryByTestId("machine-elsewhere")).not.toBeInTheDocument();
});

test("a machine's Terminal opens the drawer under the page on it", async () => {
  setup();
  renderApp("/machines");
  const toggle = await screen.findByRole("button", { name: "Toggle terminal drawer" });
  expect(toggle).toBeDisabled();
  const row = await screen.findByTestId("machine-auth-repro");
  fireEvent.click(within(row).getByRole("button", { name: /Terminal/ }));
  expect(useUi.getState()).toMatchObject({ inspector: { machine: "m1" }, drawers: { "": { open: true } } });
  expect(await screen.findByRole("complementary", { name: "Terminal drawer" })).toBeInTheDocument();
  await waitFor(() => expect(toggle).toHaveAttribute("aria-pressed", "true"));
  fireEvent.click(toggle);
  expect(screen.queryByRole("complementary", { name: "Terminal drawer" })).not.toBeInTheDocument();
});

test("filters by attachment and creator", async () => {
  const api = setup();
  renderApp("/machines");
  await screen.findByTestId("machine-auth-repro");
  await choose("Attached", "Unattached");
  await waitFor(() => expect(api.calls.some((c) => c.path === "/v1/machines" && c.query.get("attached") === "false")).toBe(true));
  await choose("Created by", "Directly");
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
  await choose("Attach scratch to a thread", "Fix flaky auth test");
  await waitFor(() => expect(api.find("POST", "/v1/machines/m2/attach")).toHaveLength(1));
  expect(api.find("POST", "/v1/machines/m2/attach")[0].body).toEqual({ thread: "t1", force: false });

  fireEvent.click(within(s).getByRole("button", { name: /Destroy/ }));
  const confirm = await screen.findByRole("dialog", { name: "Destroy scratch?" });
  expect(api.find("DELETE", "/v1/machines/m2")).toHaveLength(0);
  fireEvent.click(within(confirm).getByRole("button", { name: "Destroy" }));
  await waitFor(() => expect(api.find("DELETE", "/v1/machines/m2")).toHaveLength(1));
});

test("a new machine with the defaults sends only its project and name", async () => {
  const api = setup();
  renderApp("/machines?project=p1");
  await openNew();
  const dialog = await screen.findByRole("dialog");
  expect(within(dialog).getByRole("spinbutton", { name: "CPUs" })).toHaveValue(2);
  expect(within(dialog).getByRole("spinbutton", { name: "Memory (GiB)" })).toHaveValue(4);
  expect(within(dialog).getByRole("spinbutton", { name: "Disk (GiB)" })).toHaveValue(20);
  expect(dialog).toHaveTextContent("Default 2");
  fireEvent.change(within(dialog).getByRole("textbox", { name: "Name" }), { target: { value: "fresh" } });
  fireEvent.click(within(dialog).getByRole("button", { name: /Create machine/ }));
  await waitFor(() => expect(api.find("POST", "/v1/machines")).toHaveLength(1));
  expect(api.find("POST", "/v1/machines")[0].body).toEqual({ project: "p1", name: "fresh" });
  expect(await within(dialog).findByText("Running on cp1.")).toBeInTheDocument();
});

test("a newly assigned machine says starting while its first boot is in progress", async () => {
  const starting = machine({ id: "m4", name: "fresh", thread: null, state: "starting", generation: 2, running_since: null });
  setup({ "POST /v1/machines": starting, "GET /v1/machines/:id": starting });
  renderApp("/machines?project=p1");
  await openNew();
  const dialog = await screen.findByRole("dialog");
  fireEvent.click(within(dialog).getByRole("button", { name: /Create machine/ }));
  expect(await within(dialog).findByText("starting on cp1…")).toBeInTheDocument();
});

test("a new machine with its resources, a Nix environment, variables, a snapshot and a toleration", async () => {
  const api = setup();
  renderApp("/machines?project=p1");
  await openNew();
  const dialog = await screen.findByRole("dialog");
  const field = (name: string) => within(dialog).getByRole("spinbutton", { name });
  fireEvent.change(field("CPUs"), { target: { value: "8" } });
  fireEvent.change(field("Memory (GiB)"), { target: { value: "16" } });
  fireEvent.change(field("Disk (GiB)"), { target: { value: "50" } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Nix flake" }));
  const create = within(dialog).getByRole("button", { name: /Create machine/ });
  expect(create).toBeDisabled();
  expect(dialog).toHaveTextContent("A Nix environment needs a flake reference.");
  fireEvent.change(within(dialog).getByRole("textbox", { name: "Flake" }), { target: { value: "github:acme/envs#node" } });
  fireEvent.click(within(dialog).getByRole("button", { name: /Add variable/ }));
  fireEvent.change(within(dialog).getByRole("textbox", { name: "Variable 1 name" }), { target: { value: "1BAD" } });
  expect(dialog).toHaveTextContent("Variable names take letters");
  fireEvent.change(within(dialog).getByRole("textbox", { name: "Variable 1 name" }), { target: { value: "NODE_ENV" } });
  fireEvent.change(within(dialog).getByRole("textbox", { name: "Variable 1 value" }), { target: { value: "test" } });
  fireEvent.change(within(dialog).getByRole("textbox", { name: "From a snapshot" }), { target: { value: "fs_abc" } });
  fireEvent.click(within(dialog).getByRole("switch", { name: "May run on control-plane nodes" }));
  await choose("Attach to a thread", "Fix flaky auth test");
  fireEvent.click(create);
  await waitFor(() => expect(api.find("POST", "/v1/machines")).toHaveLength(1));
  expect(api.find("POST", "/v1/machines")[0].body).toEqual({
    project: "p1",
    cpus: 8,
    memory_bytes: 16 * 2 ** 30,
    disk_bytes: 50 * 2 ** 30,
    environment: { kind: "nix", flake: "github:acme/envs#node" },
    env: { NODE_ENV: "test" },
    from: "fs_abc",
    tolerations: ["controlplane:trusted-only"],
    thread: "t1",
  });
});

test("a machine no host can run says the cluster has no workers, and what to do", async () => {
  const waiting = machine({
    id: "m4",
    name: "fresh",
    state: "pending",
    node: null,
    host: null,
    thread: null,
    running_since: null,
    error: "no host is registered",
  });
  setup({ "POST /v1/machines": waiting, "GET /v1/machines/:id": waiting, "GET /v1/hosts": [] });
  renderApp("/machines?project=p1");
  // With no hosts at all, the page says so before anything waits.
  expect(await screen.findByTestId("placement")).toHaveTextContent("This cluster has no worker nodes");
  await openNew();
  fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: /Create machine/ }));
  const notice = await within(screen.getByRole("dialog")).findByTestId("placement");
  expect(notice).toHaveTextContent("This cluster has no worker nodes");
  expect(notice).toHaveTextContent('roles = ["controlplane", "worker"]');
  expect(notice).toHaveTextContent("/dev/kvm");
});

test("a pending machine shows why it waits", async () => {
  fakeApi({
    ...signedIn,
    "GET /v1/machines": [
      machine({
        state: "pending",
        node: null,
        error: "every ready host has a taint it doesn't tolerate (controlplane:trusted-only)",
      }),
    ],
  });
  renderApp("/machines");
  const row = await screen.findByTestId("machine-auth-repro");
  expect(within(row).getByTestId("machine-reason")).toHaveTextContent("Waiting: the only workers are control-plane nodes");
  expect(screen.getByTestId("placement")).toHaveTextContent("tolerate controlplane:trusted-only");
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

test("macOS creates inherit project capabilities unless explicitly cleared", async () => {
  const api = setup();
  renderApp("/machines?project=p1");
  await openNew();
  const dialog = await screen.findByRole("dialog");
  fireEvent.click(within(dialog).getByRole("button", { name: "macOS" }));
  fireEvent.click(within(dialog).getByRole("switch", { name: "Use project capabilities" }));
  fireEvent.click(within(dialog).getByRole("button", { name: /Create machine/ }));
  await waitFor(() => expect(api.find("POST", "/v1/machines")).toHaveLength(1));
  expect(api.find("POST", "/v1/machines")[0].body).toMatchObject({ environment: { kind: "macos" }, capabilities: [] });
});

test("project defaults are saved separately and thread machines can be kept", async () => {
  const api = setup({
    "GET /v1/projects/:project/machine-defaults": { environment: { kind: "macos" }, capabilities: ["xcode"] },
    "PUT /v1/projects/:project/machine-defaults": { environment: { kind: "macos" }, capabilities: ["xcode", "ios-simulator"] },
    "PUT /v1/machines/:id/retention": { ...attached, retained: true },
  });
  renderApp("/machines?project=p1");
  fireEvent.click(await screen.findByRole("button", { name: "Machine defaults" }));
  const dialog = await screen.findByRole("dialog");
  const caps = await within(dialog).findByRole("textbox", { name: "Default capabilities" });
  fireEvent.change(caps, { target: { value: "xcode, ios-simulator" } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Save defaults" }));
  await waitFor(() => expect(api.find("PUT", "/v1/projects/p1/machine-defaults")).toHaveLength(1));
  expect(api.find("PUT", "/v1/projects/p1/machine-defaults")[0].body).toEqual({ environment: { kind: "macos" }, capabilities: ["xcode", "ios-simulator"] });
  const row = await screen.findByTestId("machine-auth-repro");
  fireEvent.click(within(row).getByRole("button", { name: "Keep after archive" }));
  await waitFor(() => expect(api.find("PUT", "/v1/machines/m1/retention")).toHaveLength(1));
  expect(api.find("PUT", "/v1/machines/m1/retention")[0].body).toEqual({ retained: true });
});
