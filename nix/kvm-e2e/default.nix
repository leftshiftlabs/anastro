# Clusters in containers with /dev/kvm (node.nix): NixOS container systems,
# whose closure the scripts copy into a Docker volume and boot `init` from.
#   node     the KVM end-to-end lane's node (`just kvm-e2e`), running the Nix
#            package (nix/package.nix), as a node image would
#   devNode  the same, running the anastrod and anastroctl e2e.sh shares (`--dev`)
#   cluster  the KVM dev cluster's node (`just kvm-cluster`, nix/kvm-cluster),
#            running what its script shares
{ pkgs }:

let
  system =
    dev: modules:
    (import "${pkgs.path}/nixos/lib/eval-config.nix" {
      inherit (pkgs.stdenv.hostPlatform) system;
      specialArgs = { inherit dev; };
      modules = [ ./node.nix ] ++ modules;
    }).config.system.build.toplevel;
in
{
  node = system false [ ./e2e.nix ];
  devNode = system true [ ./e2e.nix ];
  cluster = system true [ ../kvm-cluster/node.nix ];
}
