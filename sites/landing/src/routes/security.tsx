import { createFileRoute } from "@tanstack/react-router";
import { docsUrl } from "../links";

export const Route = createFileRoute("/security")({
  component: Security,
  head: () => ({ meta: [{ title: "Security · Anastro" }] }),
});

const layers: { title: string; points: string[] }[] = [
  {
    title: "The image",
    points: [
      "Every node boots the same read-only system, built with Nix. Its store is checked block by block with dm-verity, so a changed file reads as an error rather than running.",
      "Production builds require your Secure Boot public keys and an external signing step. The firmware verifies the signed bootloader and kernel image; development outputs are explicitly unsigned.",
      "There is no SSH daemon, no shell to log in to and no package manager.",
    ],
  },
  {
    title: "The disk",
    points: [
      "Everything a node keeps (its key, config, secrets and database) is on a LUKS2 partition whose key is sealed by the node's TPM to its Secure Boot state.",
      "The disk opens only on the machine that sealed it. With Secure Boot keys of your own, it opens only for an image those keys signed, and stays locked if Secure Boot is turned off.",
      "Releases carry an epoch: once a node runs a security fix, older releases can no longer open its disk.",
    ],
  },
  {
    title: "Configuration",
    points: [
      "A node takes a config only if it's signed by an operator key its current config trusts, and refuses one issued before the one it runs.",
      "Releases are signed the same way, so a node upgrades only to an image you signed.",
      "Secret values never appear in config: they're references into an age-encrypted bundle, unsealed on the nodes at boot.",
    ],
  },
  {
    title: "The network",
    points: [
      "anastroctl and nodes connect over iroh, authenticated by key. A node accepts only the endpoints it has enrolled, and drops anyone else right after the handshake.",
      "Nodes need no public address. The web UI reaches your browser through the same authenticated connection, forwarded to localhost by anastroctl.",
    ],
  },
  {
    title: "Machines",
    points: [
      "Linux machines run in Cloud Hypervisor microVMs under sandboxed host users. Dedicated Apple Silicon workers run Tart macOS VMs, with commands under a non-admin guest user and isolated Softnet networking.",
      "Linux host firewall rules block machine traffic to the host, other machines and private networks. Mac workers require Tart with Softnet enabled. Physical Tart/Softnet and device isolation still need hardware verification.",
      "Git and gh use short-lived tokens scoped to one repository. Optional branch-prefix enforcement keeps write tokens in the host broker. Model provider keys stay on the control plane; approved project secrets reach machines and are scrubbed from command output.",
    ],
  },
  {
    title: "People and agents",
    points: [
      "People sign in with device keys that another of their devices approves; the web UI opens through one, so browsers hold no session to steal.",
      "Every API operation declares the role it needs, compiled into Cedar policies and enforced in one place. Agents act only as the person who started the thread.",
      "Changes are recorded in an audit log. Remote MCP grants use current project access; sampling and server questions require review by the thread's acting user. Account changes invalidate stale browser state.",
    ],
  },
];

function Security() {
  return (
    <>
      <section className="mx-auto max-w-6xl px-5 pt-10 pb-14 sm:px-8 lg:pt-16">
        <h1 className="display m-0 max-w-4xl text-[2.4rem] sm:text-6xl">
          Security from the first boot
        </h1>
        <p className="prose-measure mt-7 text-lg text-muted">
          Anastro runs code written by models next to your source and credentials. Each layer below
          assumes the one above it could fail.
        </p>
      </section>

      <section className="mx-auto max-w-6xl px-5 pb-20 sm:px-8">
        {layers.map((layer) => (
          <div
            key={layer.title}
            className="grid gap-4 border-t border-rule py-10 md:grid-cols-[minmax(0,4fr)_minmax(0,8fr)] md:gap-12"
          >
            <h2 className="display m-0 text-2xl">{layer.title}</h2>
            <ul className="m-0 grid list-none gap-4 p-0">
              {layer.points.map((point) => (
                <li key={point} className="prose-measure text-muted">
                  {point}
                </li>
              ))}
            </ul>
          </div>
        ))}

        <div className="grid gap-4 rounded-xl border border-machine/60 bg-machine/10 px-6 py-6 md:grid-cols-[minmax(0,4fr)_minmax(0,8fr)] md:gap-12">
          <h2 className="display m-0 text-xl">Where it stops today</h2>
          <div className="text-muted">
            <p className="prose-measure m-0">
              On a node that runs both the control plane and machines, a VM escape would reach the
              database and the cluster's keys. Use such nodes for trusted work and testing, and
              dedicated workers for anything else. Release signing in CI and external key managers are still to
              come.
            </p>
            <a
              href={`${docsUrl}/reference/security/`}
              className="mt-4 inline-block text-agent underline underline-offset-4"
            >
              Read the full security model
            </a>
          </div>
        </div>
      </section>
    </>
  );
}
