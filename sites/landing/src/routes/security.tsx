import { createFileRoute } from "@tanstack/react-router";
import { docsUrl, githubUrl } from "../links";
import { SectionMark } from "../components/kelp";

export const Route = createFileRoute("/security")({
  component: Security,
  head: () => ({ meta: [{ title: "Security · Anastro" }] }),
});

const layers: { title: string; points: string[] }[] = [
  {
    title: "The image",
    points: [
      "Every node boots the same read-only system, built with Nix. Its store is checked block by block with dm-verity, so a changed file reads as an error rather than running.",
      "Signed releases for x86_64 and aarch64 are built in CI, attested with build provenance, and signed with the project's Secure Boot keys from a protected release environment requiring maintainer approval. You can also build and sign images with your own keys using an external local signing step; development outputs are explicitly unsigned.",
      "There is no SSH daemon, no shell to log in to and no package manager.",
    ],
  },
  {
    title: "The disk",
    points: [
      "Everything a node keeps (its key, config, secrets and database) is on a LUKS2 partition whose key is sealed by the node's TPM to its Secure Boot state.",
      "The disk opens only on the machine that sealed it, with Secure Boot on, for an image signed by the cluster's enrolled Secure Boot and PCR keys (either the project's release keys or your own).",
      "Releases carry an epoch and a monotonic generation: nodes refuse downgrades, and once a node blesses a higher epoch, older releases can no longer open its disk.",
    ],
  },
  {
    title: "Configuration",
    points: [
      "A node takes a config only if it's signed by an operator key its current config trusts, and refuses one issued before the one it runs.",
      "Upgrades require your operator key's signature too. For published releases, anastroctl verifies the project's signature on the release manifest and signs it with your operator key; nodes accept only a manifest your operator key signed, check every file's hash against it, and check the image's Secure Boot signatures against the keys baked into their own image. Neither the project nor releases.anastro.dev can push or alter a release on your cluster.",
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
      "Machines run in Cloud Hypervisor microVMs under sandboxed host users.",
      "Host firewall rules block machine traffic to the host, other machines and private networks. Physical device isolation still needs hardware verification.",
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
      <section className="mx-auto max-w-6xl px-5 pt-4 pb-8 sm:px-8 lg:pt-6">
        <span className="pill mb-4">security model</span>
        <h1 className="display m-0 max-w-4xl text-[2.4rem] sm:text-6xl">
          Security from the first boot
        </h1>
        <p className="prose-measure mt-5 text-lg text-muted">
          Anastro runs code written by models next to your source and credentials. Each layer below
          assumes the one above it could fail.
        </p>
      </section>

      <section className="mx-auto max-w-6xl px-5 pb-14 sm:px-8">
        {layers.map((layer, i) => (
          <div
            key={layer.title}
            className="grid gap-4 border-t border-rule py-8 md:grid-cols-[minmax(0,4fr)_minmax(0,8fr)] md:gap-10"
          >
            <div>
              <SectionMark n={i + 1} of={layers.length} />
              <h2 className="display m-0 text-2xl">{layer.title}</h2>
            </div>
            <ul className="m-0 grid list-none gap-4 p-0">
              {layer.points.map((point) => (
                <li key={point} className="prose-measure text-muted">
                  {point}
                </li>
              ))}
            </ul>
          </div>
        ))}

        <div className="grid gap-4 border-t-2 border-machine pt-8 md:grid-cols-[minmax(0,4fr)_minmax(0,8fr)] md:gap-10">
          <h2 className="display m-0 text-xl">Where it stops today</h2>
          <div className="text-muted">
            <p className="prose-measure m-0">
              On a node that runs both the control plane and machines, a VM escape would reach the
              database and the cluster's keys. Use such nodes for trusted work and testing, and
              dedicated workers for anything else. A cluster's Secure Boot keys are fixed at
              install (in-place db key rotation/revocation and external key managers are still to
              come).
            </p>
            <div className="mt-4 flex flex-wrap gap-x-6 gap-y-2">
              <a
                href={`${docsUrl}/reference/security/`}
                className="text-agent underline underline-offset-4"
              >
                Read the full security model
              </a>
              <a
                href={`${githubUrl}/security/advisories/new`}
                className="text-agent underline underline-offset-4"
              >
                Report a vulnerability
              </a>
            </div>
          </div>
        </div>
      </section>
    </>
  );
}
