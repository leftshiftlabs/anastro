import { Link, createFileRoute } from "@tanstack/react-router";
import { Network, NetworkKey } from "../components/network";
import { KelpCard, SectionMark } from "../components/kelp";
import { DownloadIso } from "../components/download-iso";
import { ThreadDemo } from "../components/thread-demo";
import { docsUrl, isoUrl, latestVersion } from "../links";

export const Route = createFileRoute("/")({
  component: Home,
});

const comparisons: {
  dimension: string;
  local: string;
  cloud: string;
  diy: string;
  anastro: string;
}[] = [
  {
    dimension: "Where code runs",
    local: "Your laptop or an SSH box; stops when you close the lid",
    cloud: "Vendor cloud servers (often single-region, CPU-only)",
    diy: "Your infra, wired together across separate tools",
    anastro: "Your own x86_64 or aarch64 hardware—one box or a fleet",
  },
  {
    dimension: "Isolation",
    local: "Shared host OS, local files, and git worktrees",
    cloud: "VMs or containers on someone else's metal",
    diy: "Whatever your Terraform backend provisions",
    anastro: "Cloud Hypervisor microVMs isolated from host & LAN",
  },
  {
    dimension: "Agent control plane",
    local: "Rich multi-model threads, approvals, diffs, and apps",
    cloud: "Mostly CLI, SDK, and SSH; bring your own UI",
    diy: "Workspace manager; agent UX bolted on separately",
    anastro: "Built-in threads, steering, shared browser, diffs, apps & MCP",
  },
  {
    dimension: "Rollback & fork",
    local: "Git commits only",
    cloud: "Disk snapshots or VM forks decoupled from chat",
    diy: "Manual volume snapshots",
    anastro: "Every command snapshots; rewind thread and files together",
  },
  {
    dimension: "Secrets & supply chain",
    local: "Keys and env vars live on the same machine as the agent",
    cloud: "Vendor proxy (often paid add-on) or keys inside the VM",
    diy: "Roll your own secret broker and egress filtering",
    anastro: "Control-plane model gateway, 1hr repo tokens, scrubbed 1Password secrets & OSV package firewall",
  },
  {
    dimension: "OS & cluster ops",
    local: "Per-laptop setup; no team HA or shared state",
    cloud: "Managed, with per-VM-hour bills and vendor lock-in",
    diy: "Maintain Linux hosts, SSH, Postgres, VPNs, and upgrades",
    anastro: "Signed OS releases, one-command A/B upgrades, built-in HA Postgres, zero SSH",
  },
  {
    dimension: "Solo → org scaling",
    local: "Built for one developer at a time",
    cloud: "Costs and governance gaps grow with seats and concurrency",
    diy: "Heavy platform engineering before day one",
    anastro: "Start solo on one box; grow into a Cedar-governed org in the same git repo",
  },
];

const stages = [
  {
    step: "01",
    accent: "bg-agent",
    title: "Start solo on one box",
    subtitle: "Your own private sandbox host",
    text: "Download the signed installer ISO and boot one x86_64 or aarch64 server—even a mini PC under your desk. Right away you get isolated Linux microVMs that auto-sleep when idle, Nix environments, workspace snapshots, and threads you steer from web, desktop, or iPhone.",
  },
  {
    step: "02",
    accent: "bg-machine",
    title: "Turn on the factory via git",
    subtitle: "Flip capabilities in anastro.toml",
    text: "Commit config changes, sign with your operator key, and run anastroctl cluster apply. Turn on S3/R2/Garage durable snapshots, local workstation mounts, continuous Postgres PITR backups, GitHub PR stacks, 1Password secrets, remote MCP connectors, and the OSV package firewall—no SSH required.",
  },
  {
    step: "03",
    accent: "bg-ink/70",
    title: "Scale out to an org",
    subtitle: "HA control plane, dedicated workers, strict RBAC",
    text: "Attach dedicated worker nodes (including GPU or USB VFIO hardware) that hold zero cluster secrets, or run a 3- or 5-node HA control plane with automatic Postgres failover. Onboard teammates with enrolled device keys, Cedar policies, audit logs, and split operator/CI signing keys.",
  },
];

const configPreview = `# anastro.toml — signed in git, applied without SSH
[cluster]
control_plane = ["cp1", "cp2", "cp3"]   # 1 box solo, or 3 / 5 for HA
operator_keys = ["ed25519:…"]           # humans sign trust & machine config

[postgres]
mode = "auto"                           # single on 1 node, HA failover on 3+

[backup]
enabled = true                          # encrypted PITR to S3 or R2
store   = "backups"

[machines.package_firewall]
enabled  = true                         # block OSV malware across 6 registries
cooldown = "1d"                         # hold brand-new releases for 24h`;

const controls = [
  {
    title: "Verified, immutable OS",
    text: "Read-only Nix erofs store checked block-by-block with dm-verity, Secure Boot, and LUKS2 /var sealed to TPM 2.0 (PCR 7, PCR 11, and anti-rollback epochs). No SSH daemon, no sudo, no package manager.",
  },
  {
    title: "Split git-ops signing keys",
    text: "Every config is Ed25519-signed and pinned to a node ID, and every A/B upgrade requires your operator key's signature. Only human operator keys can change nodes, machines, or what code runs; CI gets narrow deploy keys or read-only plan keys.",
  },
  {
    title: "Network isolation & package firewall",
    text: "Host nftables blocks microVMs from your LAN, the host, and each other. Outbound npm, PyPI, crates.io, Go, RubyGems, and Maven traffic passes through anastro-egress—blocking OSV malware and holding brand-new releases for 24h.",
  },
  {
    title: "Control-plane credential boundary",
    text: "ChatGPT, Claude, Antigravity, OpenAI, and Anthropic credentials never leave the control plane. Machines only receive hour-long, single-repo GitHub tokens (with optional branch-prefix locks) and 1Password secrets scrubbed from output.",
  },
  {
    title: "Cedar policies & enrolled device keys",
    text: "Nodes connect over key-pinned iroh QUIC with no public IP and no open TCP ports. People authenticate with approved device keys—no browser cookies to steal—while every API call enforces compiled Cedar policies and writes an audit log.",
  },
  {
    title: "Human-in-the-loop approvals",
    text: "Run threads in supervised mode to approve risky commands before they run, require acting-user review on remote MCP server prompts, and steer or interrupt agents in real time from web, desktop, or iPhone.",
  },
];

const threadHighlights = [
  [
    "Steer mid-run",
    "Redirect an agent while it works, or pause for approval in supervised mode.",
  ],
  [
    "Branch and delegate",
    "Fork a thread onto machine copies, spin off sub-agents, or open a side chat.",
  ],
  [
    "Keep moving across limits",
    "Hand off context to another model account mid-thread, or auto-resume when quota resets.",
  ],
];

const workflows = [
  {
    title: "Shared workspace, live previews",
    text: "Open terminals, edit files in place, share the machine's browser with DevTools, and comment on diffs—with interactive HTML and image previews in chat.",
    path: "/using/machines/",
    link: "Explore the workspace",
  },
  {
    title: "GitHub PRs and ordered stacks",
    text: "Scoped git and gh tokens, signed API commits, inline pull request reviews, and PR stacks that merge in dependency order with automatic base retargeting.",
    path: "/using/github/",
    link: "See GitHub workflows",
  },
  {
    title: "Mount workspaces locally",
    text: "Browse encrypted snapshots read-only from your workstation, or stop a machine and take exclusive ownership of its workspace in your own editor.",
    path: "/using/workspace-mounts/",
    link: "Mount a workspace",
  },
  {
    title: "Desktop, iPhone, and two-way MCP",
    text: "Steer threads and approve commands from native macOS, Linux, Windows, and iPhone apps—or connect remote MCP servers and drive Anastro from local MCP clients.",
    path: "/using/apps/",
    link: "Set up apps and MCP",
  },
];

const steps: { title: string; text: string; command: string }[] = [
  {
    title: "Download the signed ISO",
    text: "Grab the signed x86_64 or aarch64 installer ISO, verify its build provenance, and boot via BMC or USB with Secure Boot in setup mode.",
    command: `curl -LO \\\n  ${isoUrl("x86_64")}`,
  },
  {
    title: "Initialize the config repo",
    text: "Generate anastro.toml, per-node files, your operator key, and an age-encrypted secrets bundle.",
    command: "anastroctl cluster init ~/my-cluster --cidr 10.10.0.0/24",
  },
  {
    title: "Install from a console ticket",
    text: "Boot the node and hand anastroctl its ticket. It installs itself, seals its disk to the TPM, and starts its roles.",
    command: "anastroctl cluster apply -n node1 --maintenance <ticket>",
  },
  {
    title: "Bootstrap and open the UI",
    text: "Enroll your device as the first admin, run anastroctl ui, link a model account, and start a thread.",
    command: "anastroctl cluster bootstrap",
  },
];

function Home() {
  return (
    <>
      <section className="mx-auto max-w-6xl px-5 pt-4 pb-8 sm:px-8 lg:pt-6">
        <div className="grid gap-8 lg:grid-cols-[minmax(0,8fr)_minmax(0,4fr)] lg:items-stretch">
          <div className="flex flex-col">
            <SectionMark n={1} tag="open-source appliance OS" />
            <h1
              className="display m-0 max-w-[16ch]"
              style={{ fontSize: "clamp(2.75rem, min(6.4vw, 9svh), 5.25rem)" }}
            >
              Own your agent software factory.
            </h1>
            <p className="prose-measure m-0 mt-5 text-lg text-muted">
              An immutable, git-driven OS combining a multi-provider thread control plane with
              isolated Linux microVMs on hardware you own. Start solo on one box from a signed
              installer ISO, then turn on HA, secrets, GitHub workflows, and org controls via git.
            </p>
            <div className="mt-6 flex flex-wrap items-start gap-3 lg:mt-auto lg:pt-6">
              <DownloadIso />
              <a
                href={`${docsUrl}/start/quickstart/`}
                className="rounded-full border border-ink/35 px-5 py-2.5 font-medium hover:border-ink"
              >
                Read the quickstart
              </a>
            </div>
          </div>
          <KelpCard />
        </div>
      </section>

      <section className="border-t border-rule">
        <div className="fluted relative h-36 overflow-hidden bg-[linear-gradient(90deg,var(--kelp-0),var(--kelp-25)_35%,var(--kelp-25)_65%,var(--kelp-0))] sm:h-44 lg:h-52">
          <div className="absolute inset-0 flex flex-col">
            <Network />
          </div>
        </div>
        <NetworkKey />
      </section>

      <section className="border-t border-rule bg-panel">
        <div className="mx-auto max-w-6xl px-5 py-8 sm:px-8 sm:py-14">
          <SectionMark n={2} tag="compare" />
          <h2 className="display m-0 max-w-[26ch] text-3xl sm:text-4xl">
            The agent control plane and the sandboxes, on hardware you own
          </h2>
          <p className="prose-measure mt-4 text-muted">
            Today you either run agents straight on your laptop, rent cloud sandboxes from a third
            party, or stitch together Kubernetes, Terraform, and SSH by hand. Anastro unifies the
            multi-provider thread control plane and the isolated microVM fleet into one self-hosted
            appliance OS.
          </p>

          <div className="mt-8 overflow-x-auto border border-rule bg-bg">
            <table className="w-full min-w-[46rem] border-separate border-spacing-0 text-left text-sm [&_tbody_tr>*]:border-t [&_tbody_tr>*]:border-t-rule">
              <thead>
                <tr>
                  <th className="sticky left-0 z-10 w-[7rem] bg-bg sm:w-[10.5rem] px-4 py-3 font-medium text-muted" scope="col">
                    Capability
                  </th>
                  <th className="px-4 py-3 font-medium" scope="col">
                    <span className="block text-ink">Local orchestrators</span>
                    <span className="mt-0.5 block text-xs font-normal text-muted">
                      T3 Code, Orca, Conductor
                    </span>
                  </th>
                  <th className="px-4 py-3 font-medium" scope="col">
                    <span className="block text-ink">Cloud sandboxes</span>
                    <span className="mt-0.5 block text-xs font-normal text-muted">
                      boat.dev, Sprites, E2B
                    </span>
                  </th>
                  <th className="px-4 py-3 font-medium" scope="col">
                    <span className="block text-ink">DIY self-hosted</span>
                    <span className="mt-0.5 block text-xs font-normal text-muted">
                      Coder + Terraform / K8s
                    </span>
                  </th>
                  <th
                    className="border-l border-agent/35 bg-agent/10 px-4 py-3 font-medium"
                    scope="col"
                  >
                    <span className="block text-agent">Anastro</span>
                    <span className="mt-0.5 block text-xs font-normal text-ink/80">
                      Self-hosted appliance OS
                    </span>
                  </th>
                </tr>
              </thead>
              <tbody>
                {comparisons.map((row) => (
                  <tr key={row.dimension} className="align-top">
                    <th className="sticky left-0 z-10 bg-bg px-4 py-3 font-medium text-ink" scope="row">
                      {row.dimension}
                    </th>
                    <td className="px-4 py-3 text-muted">{row.local}</td>
                    <td className="px-4 py-3 text-muted">{row.cloud}</td>
                    <td className="px-4 py-3 text-muted">{row.diy}</td>
                    <td className="border-l border-agent/35 bg-agent/5 px-4 py-3 font-medium text-ink">
                      {row.anastro}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </div>
      </section>

      <section className="border-t border-rule">
        <div className="mx-auto max-w-6xl px-5 py-8 sm:px-8 sm:py-14">
          <div className="max-w-3xl">
            <SectionMark n={3} tag="git-ops" />
            <h2 className="display m-0 text-3xl sm:text-4xl">
              Start on one box. Scale to an org in git.
            </h2>
            <p className="prose-measure mt-4 text-muted">
              Begin with a single server for private microVMs and threads. As your needs grow,
              enable storage, backups, secrets, dedicated workers, and team controls in{" "}
              <code className="font-mono text-[0.9em] text-ink">anastro.toml</code>—signed and
              rolled out through the node API with zero SSH.
            </p>
          </div>

          <div className="mt-8 grid gap-8 lg:grid-cols-[minmax(0,7fr)_minmax(0,5fr)] lg:items-start">
            <ol className="m-0 grid list-none gap-6 p-0">
              {stages.map((stage) => (
                <li
                  key={stage.step}
                  className="grid gap-3 border-t border-rule pt-5 sm:grid-cols-[3.25rem_1fr]"
                >
                  <div className="flex items-center gap-2 sm:flex-col sm:items-start sm:gap-2">
                    <span className="font-mono text-sm text-muted">{stage.step}</span>
                    <span
                      className={`block h-0.5 w-6 rounded-full ${stage.accent}`}
                      aria-hidden
                    />
                  </div>
                  <div>
                    <h3 className="m-0 text-lg leading-snug font-semibold">{stage.title}</h3>
                    <p className="m-0 mt-1 font-mono text-xs text-agent">{stage.subtitle}</p>
                    <p className="prose-measure m-0 mt-3 text-[0.95rem] text-muted">
                      {stage.text}
                    </p>
                  </div>
                </li>
              ))}
            </ol>

            <div className="overflow-hidden border border-rule bg-panel lg:sticky lg:top-6">
              <div className="flex items-center justify-between border-b border-rule px-4 py-3 font-mono text-xs text-muted">
                <span>prod/anastro.toml</span>
                <span className="text-agent">signed · git-ops</span>
              </div>
              <pre className="m-0 overflow-x-auto px-4 py-4 font-mono text-[0.76rem] leading-relaxed text-ink/90">
                <code>{configPreview}</code>
              </pre>
              <div className="border-t border-rule bg-bg/70 px-4 py-3 font-mono text-xs text-muted">
                <span className="text-agent">$</span> anastroctl cluster apply --dry-run
              </div>
            </div>
          </div>
        </div>
      </section>

      <section className="border-t border-rule bg-panel">
        <div className="mx-auto max-w-6xl px-5 py-8 sm:px-8 sm:py-14">
          <div className="flex flex-wrap items-end justify-between gap-6">
            <div>
              <SectionMark n={4} tag="guardrails" />
              <h2 className="display m-0 max-w-[24ch] text-3xl sm:text-4xl">
                Built-in security and control mechanisms
              </h2>
              <p className="prose-measure mt-4 mb-0 text-muted">
                Anastro runs code written by models next to your source and credentials. Every
                layer enforces hard boundaries—from firmware and disk encryption to package
                egress and per-action policies.
              </p>
            </div>
            <Link
              to="/security"
              className="shrink-0 rounded-full border border-ink/35 px-5 py-2.5 font-medium hover:border-ink"
            >
              Read the security architecture
            </Link>
          </div>

          <div className="mt-8 grid gap-x-8 gap-y-6 sm:grid-cols-2 lg:grid-cols-3">
            {controls.map((control) => (
              <article key={control.title} className="border-t border-rule pt-4">
                <h3 className="m-0 text-lg font-semibold">{control.title}</h3>
                <p className="mt-2.5 mb-0 text-[0.94rem] text-muted">{control.text}</p>
              </article>
            ))}
          </div>
        </div>
      </section>

      <section className="border-t border-rule">
        <div className="mx-auto max-w-6xl px-5 py-8 sm:px-8 sm:py-14">
          <div className="grid gap-10 lg:grid-cols-[minmax(0,5fr)_minmax(0,7fr)] lg:gap-12">
            <div>
              <SectionMark n={5} tag="snapshots" />
              <h2 className="display m-0 text-3xl sm:text-4xl">
                Rewind a thread, and its files with it
              </h2>
              <p className="prose-measure mt-4 text-muted">
                Because the thread control plane and microVM storage are one system, every command
                that changes files snapshots the workspace beside the step. Roll back to any turn
                and each machine rewinds with the conversation; undone steps stay on a side branch
                you can return to.
              </p>
              <dl className="m-0 mt-6 grid gap-3">
                {threadHighlights.map(([title, text]) => (
                  <div key={title} className="border-t border-rule pt-4">
                    <dt className="text-[0.95rem] font-semibold">{title}</dt>
                    <dd className="m-0 mt-1 text-sm text-muted">{text}</dd>
                  </div>
                ))}
              </dl>
            </div>
            <ThreadDemo />
          </div>

          <div className="mt-10 grid gap-x-8 gap-y-6 sm:grid-cols-2">
            {workflows.map((workflow) => (
              <article key={workflow.title} className="flex flex-col border-t border-rule pt-4">
                <h3 className="m-0 text-lg font-semibold">{workflow.title}</h3>
                <p className="prose-measure mt-2 mb-4 text-muted">{workflow.text}</p>
                <a
                  href={`${docsUrl}${workflow.path}`}
                  className="mt-auto text-agent underline underline-offset-4"
                >
                  {workflow.link}
                </a>
              </article>
            ))}
          </div>
        </div>
      </section>

      <section className="border-t border-rule bg-panel text-ink">
        <div className="mx-auto max-w-6xl px-5 py-8 sm:px-8 sm:py-14">
          <SectionMark n={6} tag="install" />
          <h2 className="display m-0 text-3xl sm:text-4xl">Boot your first node</h2>
          <p className="prose-measure mt-4 text-muted">
            Download a signed installer ISO for x86_64 or aarch64—or build and sign images with
            your own Secure Boot keys. Every node boots the same read-only OS image with Postgres,
            the scheduler, and the agent runtime built in.
          </p>

          <ol className="m-0 mt-8 grid list-none grid-cols-1 gap-x-8 gap-y-6 p-0 md:grid-cols-2">
            {steps.map((step, i) => (
              <li key={step.title} className="flex min-w-0 flex-col">
                <span className="font-mono text-sm text-muted" aria-hidden>
                  {String(i + 1).padStart(2, "0")}
                </span>
                <h3 className="mt-1 mb-0 text-lg font-semibold">{step.title}</h3>
                <p className="mt-1.5 mb-3 text-[0.95rem] text-muted">{step.text}</p>
                <code className="mt-auto block overflow-x-auto border border-rule bg-bg px-3 py-2 font-mono text-[0.78rem] break-all whitespace-pre-wrap">
                  {step.command}
                </code>
              </li>
            ))}
          </ol>

          <div className="mt-8 flex flex-wrap items-center justify-between gap-4 border border-rule bg-bg px-4 py-4">
            <div className="min-w-0 max-w-xl">
              <p className="m-0 text-sm font-semibold text-ink">
                One-command upgrades from signed releases
              </p>
              <p className="m-0 mt-0.5 text-sm text-muted">
                Verifies the project signature, signs the manifest with your operator key, and
                rolls back automatically if a node fails health checks.
              </p>
            </div>
            <code className="block max-w-full overflow-x-auto border border-rule bg-panel px-3 py-2 font-mono text-[0.78rem] whitespace-nowrap">
              anastroctl cluster upgrade --release v{latestVersion}
            </code>
          </div>

          <div className="mt-8 flex flex-wrap items-center justify-between gap-6 border-t border-rule pt-6">
            <p className="prose-measure m-0 text-sm text-muted">
              Requires x86_64 or aarch64 with UEFI and TPM 2.0. Supports S3, R2, Garage, or local
              disk storage, plus optional VFIO GPU and USB passthrough on dedicated workers.
            </p>
            <div className="flex flex-wrap items-start gap-3">
              <DownloadIso />
              <a
                href={`${docsUrl}/start/quickstart/`}
                className="rounded-full border border-ink/35 px-5 py-2.5 font-medium hover:border-ink"
              >
                Read the quickstart
              </a>
            </div>
          </div>
        </div>
      </section>
    </>
  );
}
