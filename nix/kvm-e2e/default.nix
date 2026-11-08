# The KVM end-to-end lane (§16.3, `just kvm-e2e`): the converged node of
# nix/kvm-e2e/repo as a NixOS container system. e2e.sh copies its closure into
# a Docker volume and boots its `init`.
#   node     runs the Nix package (nix/package.nix), as a node image would
#   devNode  runs the anastrod and anastroctl e2e.sh shares (`--dev`)
{ pkgs }:

let
  system =
    dev:
    (import "${pkgs.path}/nixos/lib/eval-config.nix" {
      inherit (pkgs.stdenv.hostPlatform) system;
      specialArgs = { inherit dev; };
      modules = [ ./node.nix ];
    }).config.system.build.toplevel;
in
{
  node = system false;
  devNode = system true;
}
