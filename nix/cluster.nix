# One QEMU VM per node of an Anastro config repo, on a shared virtual network
# (eth1, 192.168.1.<n>, nodes numbered in name order), via the NixOS test framework.
# The same definition backs the VM tests (nix/tests) and the local dev cluster
# (`dev = true`, driven by nix/dev/cluster.sh).
{
  pkgs,
  name,
  configDir,
  testScript ? "",
  dev ? false,
}:

let
  inherit (pkgs) lib;
  nodeNames = lib.sort lib.lessThan (
    map (lib.removeSuffix ".toml") (
      lib.attrNames (
        lib.filterAttrs (f: t: t == "regular" && lib.hasSuffix ".toml" f) (
          builtins.readDir (configDir + "/nodes")
        )
      )
    )
  );
  nodeAddr =
    n:
    lib.head (
      lib.splitString "/" (
        lib.head (lib.head (builtins.fromTOML (builtins.readFile (configDir + "/nodes/${n}.toml"))).node.network.interfaces).addresses
      )
    );
in
pkgs.testers.runNixOSTest {
  name = "anastro-${name}";

  defaults =
    { config, pkgs, ... }:
    {
      imports = [ ./modules/anastro.nix ] ++ lib.optional dev ./dev/node.nix;

      assertions = [
        {
          assertion = nodeAddr config.services.anastro.node == config.networking.primaryIPAddress;
          message = "nodes/${config.services.anastro.node}.toml: address must be ${config.networking.primaryIPAddress} (192.168.1.<n>, nodes numbered in name order)";
        }
      ];

      virtualisation = {
        memorySize = 2048;
        cores = 2;
      };

      environment.systemPackages = [
        pkgs.curl
        pkgs.jq
      ];

      # Fixed, publicly known database passwords: VMs only. secretd replaces this (§8).
      systemd.services.anastro-insecure-secrets = lib.mkIf config.services.patroni.enable {
        description = "Development database passwords";
        wantedBy = [ "multi-user.target" ];
        before = [
          "patroni.service"
          "anastro-apid.service"
        ];
        requiredBy = [
          "patroni.service"
          "anastro-apid.service"
        ];
        serviceConfig = {
          Type = "oneshot";
          RemainAfterExit = true;
        };
        script = ''
          dir=${config.services.anastro.secretsDir}
          install -d -m 0711 "$dir"
          for s in pg-superuser pg-replication pg-rewind pg-anastro pg-restapi; do
            printf 'insecure-%s' "$s" > "$dir/$s"
            chown patroni:patroni "$dir/$s"
            chmod 0400 "$dir/$s"
          done
        '';
      };
    };

  nodes = lib.genAttrs nodeNames (node: {
    services.anastro = {
      enable = true;
      inherit configDir node;
    };
  });

  inherit testScript;
}
