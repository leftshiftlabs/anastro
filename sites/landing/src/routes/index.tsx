import { Link, createFileRoute } from "@tanstack/react-router";
import { Network } from "../components/network";
import { ThreadDemo } from "../components/thread-demo";
import { docsUrl, githubUrl } from "../links";

export const Route = createFileRoute("/")({
  component: Home,
});

const specs: [string, string][] = [
  [
    "Runs on",
    "Your own x86_64 or aarch64 machines with UEFI and a TPM 2.0. One node, or three or five for high availability, plus any number of workers.",
  ],
  [
    "Agents",
    "Threads you can steer while they work, approve commands in, roll back and fork. Side chats for a quick question, sub-agents for parallel work.",
  ],
  [
    "Sandboxes",
    "Cloud Hypervisor microVMs with environments from a Nix flake. Idle machines stop and resume later on any host; upgrades live-move them without a restart.",
  ],
  [
    "Files",
    "Every command snapshots the machine's workspace, as encrypted packfiles on S3, R2 or the node's own disk.",
  ],
  [
    "Database",
    "Postgres is part of the OS: automatic failover on three nodes, continuous backups and point-in-time restore to any S3-compatible bucket.",
  ],
  [
    "Models",
    "Link a ChatGPT plan or an OpenAI or Anthropic API key once per org. Threads call models through the cluster; keys never enter a machine.",
  ],
  [
    "Access",
    "Passkeys, OIDC or Cloudflare Access for people, approved device keys for the CLI, projects with roles, and an audit log.",
  ],
  [
    "Network",
    "anastroctl and nodes connect by key over iroh. No public IP and no inbound TCP ports; anastroctl ui opens the web UI from any workstation.",
  ],
];

const steps: { title: string; text: string; command: string }[] = [
  {
    title: "Build the installer",
    text: "One Nix build gives you an ISO or a USB image. Every node of every cluster boots the same one.",
    command: "nix build .#nixosConfigurations.node-x86_64.config.system.build.iso",
  },
  {
    title: "Describe the cluster",
    text: "Write anastro.toml and a small file per node, and keep them in git. Secrets live in an encrypted bundle beside them.",
    command: "anastroctl cluster validate",
  },
  {
    title: "Hand each node its config",
    text: "Boot the node and point anastroctl at the ticket on its screen. It installs itself, encrypts its disk to its TPM and starts what its config asks for.",
    command: "anastroctl cluster apply -n node1 --maintenance <ticket>",
  },
];

function Home() {
  return (
    <>
      <section className="mx-auto flex max-w-6xl flex-col px-5 pt-6 pb-6 sm:h-[clamp(36rem,calc(100svh-4.5rem),56rem)] sm:px-8 lg:pt-10">
        <h1
          className="display m-0 max-w-[20ch]"
          style={{ fontSize: "clamp(2.4rem, min(6.2vw, 9svh), 4.75rem)" }}
        >
          Agents reach the machines they need.
        </h1>
        <div className="mt-6 grid gap-6 lg:grid-cols-[minmax(0,7fr)_minmax(0,5fr)] lg:items-end">
          <p className="prose-measure m-0 text-lg text-muted">
            Anastro runs coding agents on hardware you own. A thread joins the microVMs it needs,
            snapshots every step it takes in them, and lets go when the work is done.
          </p>
          <div className="flex flex-wrap gap-3 lg:justify-end">
            <a
              href={`${docsUrl}/start/quickstart/`}
              className="rounded-lg bg-ink px-5 py-2.5 font-medium text-bg hover:opacity-90"
            >
              Read the quickstart
            </a>
            <a
              href={githubUrl}
              className="rounded-lg border border-rule px-5 py-2.5 font-medium hover:border-muted"
            >
              View on GitHub
            </a>
          </div>
        </div>
        <div className="-mx-5 mt-6 flex h-72 min-h-0 flex-col sm:-mx-8 sm:h-auto sm:flex-1">
          <Network />
        </div>
      </section>

      <section className="border-t border-rule">
        <div className="mx-auto grid max-w-6xl gap-12 px-5 py-20 sm:px-8 lg:grid-cols-[minmax(0,5fr)_minmax(0,7fr)] lg:gap-14">
          <div>
            <h2 className="display m-0 text-3xl sm:text-4xl">Rewind a thread, and its machines with it</h2>
            <p className="prose-measure mt-5 text-muted">
              After every command that changes files, Anastro snapshots the machine's workspace and
              records it beside the step. Roll the conversation back to any step and each machine
              goes back to its files as they were; the steps after stay on a side branch you can
              return to. Fork instead to try another approach on copies.
            </p>
          </div>
          <ThreadDemo />
        </div>
      </section>

      <section className="border-t border-rule bg-panel">
        <div className="mx-auto max-w-6xl px-5 py-20 sm:px-8">
          <h2 className="display m-0 text-3xl">What you get</h2>
          <dl className="m-0 mt-10 grid gap-x-12 md:grid-cols-2">
            {specs.map(([label, text]) => (
              <div
                key={label}
                className="grid grid-cols-[7rem_1fr] gap-4 border-t border-rule py-5 sm:grid-cols-[8.5rem_1fr]"
              >
                <dt className="font-medium">{label}</dt>
                <dd className="m-0 text-muted">{text}</dd>
              </div>
            ))}
          </dl>
        </div>
      </section>

      <section className="mx-auto max-w-6xl px-5 py-20 sm:px-8">
        <h2 className="display m-0 text-3xl">No SSH, no packages, no snowflakes</h2>
        <p className="prose-measure mt-4 text-muted">
          Nodes are appliances. You never log in to one: you change the config in git, sign it, and
          apply it, and the node does the rest.
        </p>
        <ol className="m-0 mt-12 grid list-none gap-10 p-0 md:grid-cols-3 md:gap-8">
          {steps.map((step, i) => (
            <li key={step.title} className="flex flex-col">
              <span className="display text-4xl text-muted/60" aria-hidden>
                {i + 1}
              </span>
              <h3 className="mt-3 mb-0 text-lg font-semibold">{step.title}</h3>
              <p className="mt-2 mb-4 text-muted">{step.text}</p>
              <code className="mt-auto block overflow-x-auto rounded-md border border-rule bg-panel px-3 py-2 font-mono text-[0.78rem] whitespace-nowrap">
                {step.command}
              </code>
            </li>
          ))}
        </ol>
        <p className="mt-12">
          <a
            href={`${docsUrl}/start/quickstart/`}
            className="text-agent underline underline-offset-4"
          >
            Follow the full quickstart
          </a>
        </p>
      </section>

      <section className="bg-panel text-ink">
        <div className="mx-auto grid max-w-6xl gap-8 px-5 py-20 sm:px-8 md:grid-cols-[minmax(0,5fr)_minmax(0,7fr)]">
          <h2 className="display m-0 text-3xl">Made to run code you didn't write</h2>
          <div>
            <p className="prose-measure m-0 text-muted">
              Each node boots a signed, verified, read-only image and opens its disk only with the
              key its TPM holds. Configs and releases are signed by your operator key. Machines
              can't reach your network or each other, and get git tokens that expire within the
              hour. Model keys and 1Password secrets stay on the control plane.
            </p>
            <Link
              to="/security"
              className="mt-6 inline-block rounded-lg border border-rule px-5 py-2.5 font-medium hover:border-muted"
            >
              How Anastro is secured
            </Link>
          </div>
        </div>
      </section>
    </>
  );
}
