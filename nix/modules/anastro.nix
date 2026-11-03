# Anastro control-plane node (§2.1). Reads the cluster's config repo
# (anastro.toml + nodes/<name>.toml, §4) and runs the services for this node.
#
# The config here seeds the node: machined runs it until a signed one is applied
# (§4.4), and applies what it can of later changes itself (§4.5). This module
# does the rest: Postgres in single mode, or Patroni + etcd in HA mode (§6.1),
# and one systemd unit per anastrod role.
{
  config,
  lib,
  pkgs,
  ...
}:

let
  inherit (lib)
    mkOption
    mkEnableOption
    mkIf
    mkMerge
    types
    ;
  cfg = config.services.anastro;

  readToml = path: builtins.fromTOML (builtins.readFile path);
  cluster = readToml (cfg.configDir + "/anastro.toml");
  nodeFile = name: readToml (cfg.configDir + "/nodes/${name}.toml");
  node = (lib.recursiveUpdate cluster (nodeFile cfg.node)).node;

  controlPlane = cluster.cluster.control_plane;
  roles = node.roles or [ ];
  pgCfg = cluster.postgres or { };
  pgMode = pgCfg.mode or "auto";
  ha = pgMode == "ha" || (pgMode == "auto" && builtins.length controlPlane > 1);
  sync = pgCfg.synchronous or "quorum";
  maxConnections = pgCfg.max_connections or 200;
  cidr = cluster.network.private.cidr or (throw "anastro.toml: network.private.cidr is required");

  # A node's private address: the first address of its first interface (§4.3).
  privateIp =
    name:
    let
      ifaces = (nodeFile name).node.network.interfaces or [ ];
      addrs = if ifaces == [ ] then [ ] else (lib.head ifaces).addresses or [ ];
    in
    if addrs == [ ] then
      throw "nodes/${name}.toml: node.network.interfaces[0].addresses is required in HA mode"
    else
      lib.head (lib.splitString "/" (lib.head addrs));

  # A `local` backups store (§12.1, single node only) is a directory Postgres
  # archives into; its sandbox needs it to exist and be writable from boot.
  backupStore = (cluster.storage or { }).${cluster.backup.store or ""} or { };
  localStores = lib.optional (
    (backupStore.provider or "") == "local" && backupStore ? path
  ) backupStore.path;

  runRelay = cluster.iroh.run_relay or false;
  homeRelay = node.iroh.relay_url or null;
  relayPort = 3340;

  postgresql = pkgs.postgresql_17;

  # machined owns the node's iroh key (§5.1) in a directory only root can write.
  nodeStateDir = "/var/lib/anastro-node";
  identitiesFile = "${cfg.stateDir}/identities.json";
  apiSocket = "/run/anastro-apid/api.sock";
  services = [
    "apid=anastro-apid.service"
    (if ha then "postgres=patroni.service" else "postgres=postgresql.service")
  ]
  ++ lib.optional ha "etcd=etcd.service"
  ++ lib.optional runRelay "relay=anastro-relay.service";
  secret = name: "${cfg.secretsDir}/${name}";

  databaseUrl =
    if ha then
      "postgres://anastro@${
        lib.concatMapStringsSep "," (n: "${privateIp n}:5432") controlPlane
      }/anastro?target_session_attrs=read-write"
    else
      "postgres:///anastro?host=/run/postgresql&user=anastro";

  anastrod = lib.getExe' cfg.package "anastrod";

  # WAL-G with the environment machined renders from the node's config (§7.2).
  # Postgres archives through it; with backups off, WAL is dropped rather than
  # kept until it fills the disk.
  walgEnv = "/run/anastro-backup/walg.env";
  walg = pkgs.writeShellScriptBin "anastro-walg" ''
    if [ ! -r ${walgEnv} ]; then
      echo "anastro-walg: ${walgEnv} isn't written yet (machined)" >&2
      exit 1
    fi
    set -a
    . ${walgEnv}
    set +a
    if [ "''${ANASTRO_BACKUP:-}" = off ]; then
      [ "$1" = wal-push ] && exit 0
      echo "anastro-walg: backups are off (backup.enabled)" >&2
      exit 1
    fi
    exec ${lib.getExe pkgs.wal-g} "$@"
  '';
  archive = {
    archive_mode = "on";
    archive_timeout = 60;
    archive_command = "${lib.getExe walg} wal-push %p";
  };
in
{
  options.services.anastro = {
    enable = mkEnableOption "an Anastro control-plane node";

    package = mkOption {
      type = types.package;
      default = pkgs.callPackage ../package.nix { };
      defaultText = lib.literalExpression "pkgs.callPackage ./nix/package.nix { }";
      description = "Package providing `anastrod` and `anastroctl`.";
    };

    configDir = mkOption {
      type = types.path;
      description = "Config repo containing `anastro.toml` and `nodes/<name>.toml`.";
    };

    node = mkOption {
      type = types.str;
      description = "This node's name (a file in `configDir/nodes`).";
    };

    validateConfig = mkOption {
      type = types.bool;
      default = true;
      description = "Run `anastroctl validate` on `configDir` as part of the system build.";
    };

    stateDir = mkOption {
      type = types.str;
      default = "/var/lib/anastro";
    };

    enrolledFile = mkOption {
      type = types.str;
      default = "/var/lib/anastro-enrolled/endpoints";
      description = ''
        Endpoint IDs allowed to use this node's relay (one per line). `apid`
        writes it from Postgres (§11.4); the relay only reads it.
      '';
    };

    bootstrapAdminFile = mkOption {
      type = types.str;
      default = "/var/lib/anastro-bootstrap/admin";
      description = ''
        Holds one endpoint ID (`anastroctl device id`). While the cluster has no
        users, that device becomes the first cluster admin (§18.3). Root writes it;
        `apid` only reads it, and ignores it once any user exists.
      '';
    };

    secretsDir = mkOption {
      type = types.str;
      default = "/run/anastro-secrets";
      description = ''
        Credentials. In HA mode, readable by the `patroni` user: database
        passwords (`pg-superuser`, `pg-replication`, `pg-rewind`, `pg-anastro`)
        and the password for Patroni's unsafe REST endpoints (`pg-restapi`).
        Secret references in the config resolve to files here, read by
        machined: `secret:a/b` is `a/b`. A stand-in
        until secretd delivers them as systemd credentials (§8.6).
      '';
    };

    irohListen = mkOption {
      type = types.str;
      default = "0.0.0.0:7444";
      description = "UDP address of the node's iroh endpoint, owned by machined (§5.2, §11.1).";
    };

    apid = {
      listen = mkOption {
        type = types.str;
        default = "127.0.0.1:7443";
      };
      uiDir = mkOption {
        type = types.nullOr types.str;
        default = null;
        description = "Directory with the built web UI.";
      };
    };
  };

  config = mkIf cfg.enable (mkMerge [
    {
      assertions = [
        {
          assertion = builtins.elem "controlplane" roles;
          message = "services.anastro: node ${cfg.node} has no controlplane role; only control-plane nodes are implemented";
        }
        {
          assertion = builtins.elem cfg.node controlPlane;
          message = "services.anastro: ${cfg.node} is not listed in cluster.control_plane";
        }
      ];
      warnings = lib.optional (builtins.elem "worker" roles) "services.anastro: the worker role is not implemented yet; ${cfg.node} runs control-plane services only";

      system.checks = lib.optional cfg.validateConfig (
        pkgs.runCommand "anastro-validate-${cluster.cluster.name}" { } ''
          ${lib.getExe' cfg.package "anastroctl"} -C ${cfg.configDir} validate
          touch $out
        ''
      );

      environment.systemPackages = [
        cfg.package
        walg
      ];
      environment.etc."anastro".source = cfg.configDir;
      environment.variables.ANASTRO_CONFIG_DIR = "/etc/anastro";

      # iroh is outbound/hole-punched but must be reachable directly on the private network (§11.1).
      networking.firewall.allowedUDPPorts = [ 7444 ];

      users.users.anastro = {
        isSystemUser = true;
        group = "anastro";
        home = cfg.stateDir;
      };
      users.groups.anastro = { };
      systemd.tmpfiles.rules = [
        "d ${cfg.stateDir} 0750 anastro anastro -"
        "d ${builtins.dirOf cfg.enrolledFile} 0755 anastro anastro -"
      ];

      # §2.1: the node API, and the node's iroh endpoint. Root: it inspects and
      # restarts services, and will apply config and upgrades.
      systemd.services.anastro-machined = {
        description = "Anastro node API (machined)";
        wantedBy = [ "multi-user.target" ];
        wants = [ "network-online.target" ];
        after = [ "network-online.target" ];
        # runuser and psql: Postgres settings, WAL-G and pg_stat_archiver.
        path = [
          config.systemd.package
          pkgs.util-linux
          postgresql
        ];
        environment = {
          ANASTRO_NODE_NAME = cfg.node;
          ANASTRO_CONFIG_SEED = "${cfg.configDir}";
          ANASTRO_CONFIG_STATE = "${nodeStateDir}/config.json";
          ANASTRO_WALG = lib.getExe walg;
          ANASTRO_WALG_ENV = walgEnv;
          ANASTRO_SECRETS_DIR = cfg.secretsDir;
          ANASTRO_PG_USER = if ha then "patroni" else "postgres";
          ANASTRO_PG_SOCKET = if ha then "/run/patroni" else "/run/postgresql";
          ANASTRO_PGDATA =
            if ha then config.services.patroni.postgresqlDataDir else config.services.postgresql.dataDir;
          ANASTRO_IROH_LISTEN = cfg.irohListen;
          # TODO: the node key belongs on STATE, sealed by the TPM (§3.2, §5.1).
          ANASTRO_IROH_KEY = "${nodeStateDir}/iroh.key";
          ANASTRO_IDENTITIES_FILE = identitiesFile;
          ANASTRO_API_SOCKET = apiSocket;
          ANASTRO_SERVICES = lib.concatStringsSep "," services;
          RUST_LOG = "info";
        }
        // lib.optionalAttrs (homeRelay != null) { ANASTRO_HOME_RELAY = homeRelay; }
        // lib.optionalAttrs ha {
          ANASTRO_PATRONI_URL = "http://${privateIp cfg.node}:8008";
          ANASTRO_PATRONI_USERNAME = "anastro";
          ANASTRO_PATRONI_PASSWORD_FILE = "%d/patroni-api";
        };
        serviceConfig = {
          ExecStart = "${anastrod} machined";
          LoadCredential = lib.optional ha "patroni-api:${secret "pg-restapi"}";
          Restart = "always";
          RestartSec = 1;
          StateDirectory = "anastro-node";
          StateDirectoryMode = "0755";
          ProtectHome = true;
          PrivateTmp = true;
        };
      };

      systemd.services.anastro-apid = {
        description = "Anastro cluster API (apid)";
        wantedBy = [ "multi-user.target" ];
        wants = [ "network-online.target" ];
        after = [
          "network-online.target"
          (if ha then "patroni.service" else "postgresql.service")
        ];
        # Keep retrying while Postgres elects a primary.
        unitConfig.StartLimitIntervalSec = 0;
        environment = {
          ANASTRO_LISTEN = cfg.apid.listen;
          ANASTRO_DATABASE_URL = databaseUrl;
          ANASTRO_API_SOCKET = apiSocket;
          ANASTRO_NODE_NAME = cfg.node;
          ANASTRO_NODE_ID_FILE = "${nodeStateDir}/iroh.id";
          ANASTRO_IDENTITIES_FILE = identitiesFile;
          ANASTRO_BOOTSTRAP_ADMIN_FILE = cfg.bootstrapAdminFile;
          RUST_LOG = "info";
        }
        // lib.optionalAttrs runRelay { ANASTRO_RELAY_ENROLLED = cfg.enrolledFile; }
        // lib.optionalAttrs (cfg.apid.uiDir != null) { ANASTRO_UI_DIR = cfg.apid.uiDir; }
        // lib.optionalAttrs ha { ANASTRO_DATABASE_PASSWORD_FILE = "%d/db-password"; };
        serviceConfig = {
          ExecStart = "${anastrod} apid";
          User = "anastro";
          Group = "anastro";
          Restart = "always";
          RestartSec = 2;
          LoadCredential = lib.optional ha "db-password:${secret "pg-anastro"}";
          # Only machined (root) can reach the socket: whoever can connect may
          # claim to be any iroh peer.
          RuntimeDirectory = "anastro-apid";
          RuntimeDirectoryMode = "0700";
          ReadWritePaths = [
            cfg.stateDir
            (builtins.dirOf cfg.enrolledFile)
          ];

          CapabilityBoundingSet = "";
          LockPersonality = true;
          MemoryDenyWriteExecute = true;
          NoNewPrivileges = true;
          PrivateDevices = true;
          PrivateTmp = true;
          ProtectClock = true;
          ProtectControlGroups = true;
          ProtectHome = true;
          ProtectHostname = true;
          ProtectKernelLogs = true;
          ProtectKernelModules = true;
          ProtectKernelTunables = true;
          ProtectSystem = "strict";
          RestrictAddressFamilies = [
            "AF_INET"
            "AF_INET6"
            "AF_UNIX"
          ];
          RestrictNamespaces = true;
          RestrictRealtime = true;
          SystemCallArchitectures = "native";
        };
      };
    }

    # §11.3: this node's relay, for enrolled endpoints only. cloudflared routes
    # node.iroh.relay_url here over the private network; it terminates TLS.
    (mkIf runRelay {
      systemd.services.anastro-relay = {
        description = "Anastro iroh relay";
        wantedBy = [ "multi-user.target" ];
        after = [ "network-online.target" ];
        wants = [ "network-online.target" ];
        environment = {
          ANASTRO_RELAY_LISTEN = "${privateIp cfg.node}:${toString relayPort}";
          ANASTRO_IROH_ENROLLED = cfg.enrolledFile;
          RUST_LOG = "info";
        };
        serviceConfig = {
          ExecStart = "${anastrod} relay";
          # No keys, no state, no database: an internet-facing process gets nothing to steal.
          DynamicUser = true;
          Restart = "always";
          RestartSec = 1;
          IPAddressDeny = "any";
          IPAddressAllow = [
            "localhost"
            cidr
          ];
          CapabilityBoundingSet = "";
          LockPersonality = true;
          MemoryDenyWriteExecute = true;
          NoNewPrivileges = true;
          PrivateDevices = true;
          PrivateTmp = true;
          ProtectClock = true;
          ProtectControlGroups = true;
          ProtectHome = true;
          ProtectHostname = true;
          ProtectKernelLogs = true;
          ProtectKernelModules = true;
          ProtectKernelTunables = true;
          ProtectProc = "invisible";
          ProcSubset = "pid";
          ProtectSystem = "strict";
          RestrictAddressFamilies = [
            "AF_INET"
            "AF_INET6"
          ];
          RestrictNamespaces = true;
          RestrictRealtime = true;
          SystemCallArchitectures = "native";
          SystemCallFilter = [
            "@system-service"
            "~@privileged"
          ];
        };
      };
      networking.nftables.enable = true;
      networking.firewall.extraInputRules = ''
        ip saddr ${cidr} tcp dport ${toString relayPort} accept
      '';
    })

    (mkIf (!ha) {
      systemd.tmpfiles.rules = map (p: "d ${p} 0700 postgres postgres -") localStores;
      systemd.services.postgresql.serviceConfig.ReadWritePaths = localStores;
      services.postgresql = {
        enable = true;
        package = postgresql;
        ensureDatabases = [ "anastro" ];
        ensureUsers = [
          {
            name = "anastro";
            ensureDBOwnership = true;
          }
        ];
        settings = {
          max_connections = maxConnections;
        }
        // archive;
      };
    })

    (mkIf ha (
      let
        ip = privateIp cfg.node;
        ips = map privateIp controlPlane;
        postBootstrap = pkgs.writeShellScript "anastro-post-bootstrap" ''
          set -eu
          ${lib.getExe' postgresql "psql"} "$1" -v ON_ERROR_STOP=1 -v pw="$ANASTRO_DB_PASSWORD" <<'SQL'
          CREATE ROLE anastro LOGIN PASSWORD :'pw';
          CREATE DATABASE anastro OWNER anastro;
          SQL
        '';
      in
      {
        assertions = [
          {
            assertion = lib.length controlPlane >= 3 && lib.mod (lib.length controlPlane) 2 == 1;
            message = "services.anastro: HA mode needs 3 or 5 control-plane nodes";
          }
        ];

        # etcd is Patroni's consensus store only (§2.1). TODO: peer mTLS from the cluster CA (§11.1).
        services.etcd = {
          enable = true;
          name = cfg.node;
          listenClientUrls = [
            "http://${ip}:2379"
            "http://127.0.0.1:2379"
          ];
          advertiseClientUrls = [ "http://${ip}:2379" ];
          listenPeerUrls = [ "http://${ip}:2380" ];
          initialAdvertisePeerUrls = [ "http://${ip}:2380" ];
          initialCluster = map (n: "${n}=http://${privateIp n}:2380") controlPlane;
          initialClusterState = "new";
          initialClusterToken = cluster.cluster.id or cluster.cluster.name;
        };

        services.patroni = {
          enable = true;
          postgresqlPackage = postgresql;
          scope = cluster.cluster.name;
          name = cfg.node;
          nodeIp = ip;
          otherNodesIps = lib.remove ip ips;
          softwareWatchdog = true;
          environmentFiles = {
            PATRONI_SUPERUSER_PASSWORD = secret "pg-superuser";
            PATRONI_REPLICATION_PASSWORD = secret "pg-replication";
            PATRONI_REWIND_PASSWORD = secret "pg-rewind";
            ANASTRO_DB_PASSWORD = secret "pg-anastro";
            # Switchover, restart, reinit and config changes need it; reads don't.
            PATRONI_RESTAPI_PASSWORD = secret "pg-restapi";
          };
          settings = {
            etcd3.hosts = map (i: "${i}:2379") ips;
            bootstrap = {
              dcs = {
                ttl = 30;
                loop_wait = 10;
                retry_timeout = 10;
                maximum_lag_on_failover = 1048576;
                # §6.1: quorum = commit waits for at least one replica.
                synchronous_mode = sync != "off";
                synchronous_node_count = if sync == "all" then lib.length controlPlane - 1 else 1;
                postgresql = {
                  use_pg_rewind = true;
                  use_slots = true;
                  parameters = {
                    max_connections = maxConnections;
                    wal_level = "replica";
                    wal_log_hints = "on";
                    hot_standby = "on";
                  };
                };
              };
              initdb = [
                { encoding = "UTF8"; }
                "data-checksums"
              ];
              post_bootstrap = "${postBootstrap}";
            };
            postgresql = {
              authentication = {
                superuser.username = "postgres";
                replication.username = "replicator";
                rewind.username = "rewind";
              };
              parameters = {
                listen_addresses = "${ip},127.0.0.1";
                inherit (archive) archive_mode archive_timeout archive_command;
                unix_socket_directories = "/run/patroni";
                password_encryption = "scram-sha-256";
              };
              pg_hba = [
                "local all postgres peer map=patroni"
                "host all postgres 127.0.0.1/32 scram-sha-256"
                "host all postgres ${cidr} scram-sha-256"
                "host all rewind ${cidr} scram-sha-256"
                "host replication replicator ${cidr} scram-sha-256"
                "host anastro anastro ${cidr} scram-sha-256"
                "host anastro anastro 127.0.0.1/32 scram-sha-256"
              ];
              pg_ident = [ "patroni patroni postgres" ];
            };
          };
        };

        systemd.services.patroni = {
          environment.PATRONI_RESTAPI_USERNAME = "anastro";
          wants = [ "etcd.service" ];
          after = [ "etcd.service" ];
          serviceConfig.RuntimeDirectory = "patroni";
          unitConfig.StartLimitIntervalSec = 0;
        };

        networking.nftables.enable = true;
        networking.firewall.extraInputRules = ''
          ip saddr ${cidr} tcp dport { 5432, 8008, 2379, 2380 } accept
        '';
      }
    ))
  ]);
}
