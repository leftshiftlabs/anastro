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
  # Machines besides the cluster's nodes, numbered after them.
  extraNodes ? { },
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
          assertion =
            !config.services.anastro.enable
            || nodeAddr config.services.anastro.node == config.networking.primaryIPAddress;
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

      # Fixed, publicly known secrets: VMs only. secretd replaces this (§8).
      systemd.services.anastro-insecure-secrets = lib.mkIf config.services.anastro.enable {
        description = "Development secrets";
        wantedBy = [ "multi-user.target" ];
        before = [
          "anastro-apid.service"
          "anastro-machined.service"
        ]
        ++ lib.optional config.services.patroni.enable "patroni.service";
        requiredBy = [
          "anastro-apid.service"
          "anastro-machined.service"
        ]
        ++ lib.optional config.services.patroni.enable "patroni.service";
        serviceConfig = {
          Type = "oneshot";
          RemainAfterExit = true;
        };
        script = ''
          dir=${config.services.anastro.secretsDir}
          install -d -m 0711 "$dir"
          ${lib.optionalString config.services.patroni.enable ''
            for s in pg-superuser pg-replication pg-rewind pg-anastro pg-restapi; do
              printf 'insecure-%s' "$s" > "$dir/$s"
              chown patroni:patroni "$dir/$s"
              chmod 0400 "$dir/$s"
            done
          ''}
          # Backups (§7): the test S3 server's credentials, and the WAL-G key.
          install -d -m 0700 "$dir/storage/backups" "$dir/backup"
          printf anastro > "$dir/storage/backups/access_key_id"
          printf insecure-backups > "$dir/storage/backups/secret_access_key"
          printf '%064d' 7 > "$dir/backup/encryption_key"
          chmod 0400 "$dir/storage/backups/"* "$dir/backup/"*
        '';
      };
    };

  nodes =
    lib.genAttrs nodeNames (node: {
      services.anastro = {
        enable = true;
        inherit configDir node;
      };
    })
    // extraNodes;

  inherit testScript;
}
