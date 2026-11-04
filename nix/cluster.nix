# One QEMU VM per node of an Anastro config repo, on a shared virtual network
# (eth1, 192.168.1.<n>, nodes numbered in name order), via the NixOS test framework.
# The same definition backs the VM tests (nix/tests) and the local dev cluster
# (`dev = true`, driven by nix/dev/cluster.sh).
#
# Every node runs the same config-free image (nix/modules/anastro.nix) and gets
# its config the way real hardware would (§4.4): in tests, a read-only ANASTROCFG
# disk holding its signed config, or none (`seedDisks = false`), leaving the node
# in maintenance mode for the test to apply one (§3.4); in the dev cluster, a
# file that `just cluster up` signs into the shared directory.
{
  pkgs,
  name,
  configDir,
  testScript ? "",
  dev ? false,
  seedDisks ? true,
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

  # The dev operator key (cluster.operator_keys in nix/clusters/*): publicly
  # known, VMs only.
  operatorKey = "12120cf9a51739ba3610e8db086f453293ea695bcf8a4c50119d6e7a4ac1e8a6";
  operatorKeyBytes = lib.concatMapStrings (i: "\\x" + lib.substring (i * 2) 2 operatorKey) (
    lib.range 0 31
  );
  anastroctl = lib.getExe' (pkgs.callPackage ./package.nix { }) "anastroctl";
  seedDisk =
    node:
    pkgs.runCommand "anastrocfg-${name}-${node}"
      {
        nativeBuildInputs = [
          pkgs.dosfstools
          pkgs.mtools
        ];
      }
      ''
        printf '${operatorKeyBytes}' > operator.key
        ${anastroctl} -C ${configDir} --operator-key operator.key \
          config sign -n ${node} --issued-at 1 -o config.json
        truncate -s 4M $out
        mkfs.vfat -n ANASTROCFG $out
        mcopy -i $out config.json ::config.json
      '';
in
pkgs.testers.runNixOSTest {
  name = "anastro-${name}";

  defaults =
    { config, pkgs, ... }:
    {
      virtualisation = {
        memorySize = 2048;
        cores = 2;
      };

      environment.systemPackages = [
        pkgs.curl
        pkgs.jq
      ];
    };

  nodes =
    lib.genAttrs nodeNames (
      node:
      { config, ... }:
      {
        imports = [ ./modules/anastro.nix ] ++ lib.optional dev ./dev/node.nix;
        services.anastro.enable = true;

        assertions = [
          {
            assertion = nodeAddr node == config.networking.primaryIPAddress;
            message = "nodes/${node}.toml: address must be ${config.networking.primaryIPAddress} (192.168.1.<n>, nodes numbered in name order)";
          }
        ];

        # The operator's checkout, for tests that edit and apply it.
        environment.etc."anastro-repo".source = configDir;

        virtualisation.qemu.options = lib.optionals (!dev && seedDisks) [
          "-drive if=none,id=anastrocfg,format=raw,readonly=on,file=${seedDisk node}"
          "-device virtio-blk-pci,drive=anastrocfg"
        ];
        systemd.services.anastro-machined.environment = lib.mkIf dev {
          ANASTRO_CONFIG_SEED = "/anastro-dev/seeds/${node}.json";
        };

        # Fixed, publicly known secrets: VMs only. secretd replaces this (§8).
        systemd.services.anastro-insecure-secrets = {
          description = "Development secrets";
          wantedBy = [ "multi-user.target" ];
          before = [ "anastro-machined.service" ];
          requiredBy = [ "anastro-machined.service" ];
          serviceConfig = {
            Type = "oneshot";
            RemainAfterExit = true;
          };
          script = ''
            dir=${config.services.anastro.secretsDir}
            install -d -m 0711 "$dir"
            for s in pg-superuser pg-replication pg-rewind pg-anastro pg-restapi; do
              printf 'insecure-%s' "$s" > "$dir/$s"
              chmod 0400 "$dir/$s"
            done
            # Backups (§7): the test S3 server's credentials, and the WAL-G key.
            install -d -m 0700 "$dir/storage/backups" "$dir/backup"
            printf anastro > "$dir/storage/backups/access_key_id"
            printf insecure-backups > "$dir/storage/backups/secret_access_key"
            printf '%064d' 7 > "$dir/backup/encryption_key"
            chmod 0400 "$dir/storage/backups/"* "$dir/backup/"*
          '';
        };
      }
    )
    // extraNodes;

  inherit testScript;
}
