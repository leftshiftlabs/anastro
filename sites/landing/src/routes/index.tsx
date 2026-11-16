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
    "Project and one-off threads you can steer, approve commands in, roll back and fork. Side chats for questions, sub-agents for parallel work, and context handoffs when you switch model accounts.",
  ],
  [
    "Sandboxes",
    "Linux microVMs with Nix environments, plus macOS VMs on dedicated Apple Silicon Tart workers. Request worker capabilities for Xcode, GPUs or USB controllers. Compatible Linux machines can move live.",
  ],
  [
    "Files",
    "Every command checkpoints the workspace into encrypted packs on S3, R2 or local disk. Pin snapshots, mount them on your computer, and keep selected machines after their thread is archived.",
  ],
  [
    "Database",
    "Postgres is part of the OS: automatic failover on three nodes, continuous backups and point-in-time restore to any S3-compatible bucket.",
  ],
  [
    "Models",
    "Link a ChatGPT or Claude plan, or an OpenAI or Anthropic API key, once per org. Credentials stay on the control plane. Choose whether a limited thread resumes when the provider limit resets.",
  ],
  [
    "GitHub",
    "Scoped credentials for git and gh, signed API commits, pull request reviews and comments, and PR stacks with merge order and retargeting.",
  ],
  [
    "MCP",
    "Connectors bring remote tools, resources and prompts, with per-user accounts and human review for server questions. MCP clients on your computer use Anastro through anastroctl or the desktop app.",
  ],
  [
    "Apps",
    "A web UI and CLI, native desktop apps for macOS, Linux and Windows, and an iPhone app paired by QR code. Build the apps from source while there are no published releases.",
  ],
  [
    "Access",
    "Approved device keys for people, the web UI opened through them, projects with roles, and an audit log.",
  ],
  [
    "Network",
    "anastroctl and nodes connect by key over iroh. No public IP and no inbound TCP ports; anastroctl ui opens the web UI from any workstation.",
  ],
];

const steps: { title: string; text: string; command: string }[] = [
  {
    title: "Build the installer",
    text: "Production images need your Secure Boot keys and an external signing step. The command below builds an unsigned installer for a local VM experiment.",
    command: "nix build .#nixosConfigurations.dev-node-x86_64.config.system.build.developmentIso",
  },
  {
    title: "Describe the cluster",
    text: "Generate your operator key, write anastro.toml and a file per node, and initialize the encrypted secrets bundle. Development nodes explicitly disable Secure Boot checks.",
    command: "anastroctl cluster validate",
  },
  {
    title: "Hand each node its config",
    text: "Boot the node and point anastroctl at the ticket on its screen. It installs itself, encrypts its disk to its TPM and starts what its config asks for.",
    command: "anastroctl cluster apply -n node1 --maintenance <ticket>",
  },
  {
    title: "Bootstrap and sign in",
    text: "Save the node endpoints printed by install, then bootstrap. On an empty cluster, your device becomes its first admin. Open anastroctl ui and link a model account.",
    command: "anastroctl cluster bootstrap",
  },
];

const workflows = [
  {
    title: "Build with the agent",
    text: "Share terminals and a browser, edit files, and comment on diffs. Interactive HTML and workspace image galleries keep previews in the conversation.",
    path: "/using/machines/",
    link: "Explore the workspace",
  },
  {
    title: "Review and ship on GitHub",
    text: "Open and link pull requests, read checks and conversations, post inline reviews and merge a stack in dependency order.",
    path: "/using/github/",
    link: "See GitHub workflows",
  },
  {
    title: "Use your own local tools",
    text: "Read a Portable snapshot from your workstation, or stop a machine and take exclusive ownership of its workspace for local editing.",
    path: "/using/workspace-mounts/",
    link: "Mount a workspace",
  },
  {
    title: "Keep up from your phone",
    text: "Pair the iPhone app from a signed-in device. Read threads, steer work and answer approvals, with reconnection when you return to the app.",
    path: "/using/apps/",
    link: "Set up the apps",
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
            Anastro runs coding agents on hardware you own. Start a thread, give it the Linux or Mac
            machines it needs, and steer the work from your browser, desktop or phone. Workspace
            snapshots let you roll its files back with the conversation.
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

      <section className="border-t border-rule">
        <div className="mx-auto max-w-6xl px-5 py-20 sm:px-8">
          <h2 className="display m-0 text-3xl">Work with the agent, wherever you are</h2>
          <div className="mt-10 grid gap-8 sm:grid-cols-2">
            {workflows.map((workflow) => (
              <article key={workflow.title} className="flex flex-col border-t border-rule pt-5">
                <h3 className="m-0 text-lg font-semibold">{workflow.title}</h3>
                <p className="prose-measure mt-3 text-muted">{workflow.text}</p>
                <a href={`${docsUrl}${workflow.path}`} className="mt-auto text-agent underline underline-offset-4">
                  {workflow.link}
                </a>
              </article>
            ))}
          </div>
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
          <p className="prose-measure mt-8 text-sm text-muted">
            Mac workers, physical device assignments and live storage still have hardware or service
            checks to complete. Mac and device-backed machines cannot live-move. Read the{" "}
            <a href={`${docsUrl}/reference/limitations/`} className="text-agent underline underline-offset-4">
              current limitations
            </a>{" "}
            before planning a deployment.
          </p>
        </div>
      </section>

      <section className="mx-auto max-w-6xl px-5 py-20 sm:px-8">
        <h2 className="display m-0 text-3xl">An appliance OS for your cluster</h2>
        <p className="prose-measure mt-4 text-muted">
          Linux cluster nodes boot a verified, read-only OS. Change the config in git, sign it and
          apply it through the node API. Dedicated Mac workers use a separate provisioning path.
        </p>
        <ol className="m-0 mt-12 grid list-none grid-cols-1 gap-10 p-0 md:grid-cols-2 md:gap-8">
          {steps.map((step, i) => (
            <li key={step.title} className="flex min-w-0 flex-col">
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
              hour. Model provider keys stay on the control plane. Project secrets reach approved machines,
              and command output is scrubbed before the agent reads it.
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
