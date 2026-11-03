# NixOS VM tests (§16.3). Run one with `just vm-test <name>`.
{ pkgs }:

let
  cluster = import ../cluster.nix;
in
{
  single = cluster {
    inherit pkgs;
    name = "single";
    configDir = ../clusters/single;
    testScript = builtins.readFile ./single.py;
  };

  ha = cluster {
    inherit pkgs;
    name = "ha";
    configDir = ../clusters/ha;
    testScript = builtins.readFile ./ha.py;
  };
}
