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
      "With Secure Boot keys of your own, the bootloader and kernel image are signed and the firmware refuses anything else.",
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
      "Each machine is its own Cloud Hypervisor microVM, run as an unprivileged, sandboxed user.",
      "Its firewall drops traffic to other machines, to the host, and to every private and local network the host can reach. It gets the internet and nothing else.",
      "Git access is a token for one repository that expires within the hour. Model calls go through the control plane's gateway, so provider keys never enter a machine.",
    ],
  },
  {
    title: "People and agents",
    points: [
      "People sign in with passkeys, OIDC or Cloudflare Access; the CLI uses device keys that a signed-in device approves.",
      "Every API operation declares the role it needs, compiled into Cedar policies and enforced in one place. Agents act only as the person who started the thread.",
      "Changes are recorded in an audit log.",
    ],
  },
];

function Security() {
  return (
    <>
      <section className="mx-auto max-w-6xl px-5 pt-10 pb-14 sm:px-8 lg:pt-16">
        <h1 className="nameplate m-0 max-w-4xl text-[2.4rem] sm:text-6xl">
          Security from the first boot
        </h1>
        <p className="prose-measure mt-7 text-lg text-graphite">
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
            <h2 className="wide m-0 text-2xl">{layer.title}</h2>
            <ul className="m-0 grid list-none gap-4 p-0">
              {layer.points.map((point) => (
                <li key={point} className="prose-measure text-graphite">
                  {point}
                </li>
              ))}
            </ul>
          </div>
        ))}

        <div className="grid gap-4 rounded-xl border border-signal/70 bg-signal/10 px-6 py-6 md:grid-cols-[minmax(0,4fr)_minmax(0,8fr)] md:gap-12">
          <h2 className="wide m-0 text-xl">Where it stops today</h2>
          <div className="text-graphite">
            <p className="prose-measure m-0">
              On a node that runs both the control plane and machines, a VM escape would reach the
              database and the cluster's keys. Use such nodes for trusted work and testing, and
              dedicated workers for anything else. Release signing in CI and external key managers are still to
              come.
            </p>
            <a
              href={`${docsUrl}/reference/security/`}
              className="mt-4 inline-block text-cobalt underline underline-offset-4"
            >
              Read the full security model
            </a>
          </div>
        </div>
      </section>
    </>
  );
}
