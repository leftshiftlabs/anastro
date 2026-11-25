# Anastro control-plane node (§2.1, §3). The same on every node of every
# cluster: it carries no cluster config. machined takes the node's config from
# an ANASTROCFG disk (§4.4) or `anastroctl cluster apply`, renders every service's
# settings from it under /run/anastro, and starts what the node needs. The
# other services here stay dormant until it does: Postgres alone in single mode,
# or Patroni + etcd in HA mode (§6.1), then apid and the relay.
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
    types
    ;
  cfg = config.services.anastro;

  postgresql = pkgs.postgresql_17;
  # Every major the image ships: the running one, and the next, to upgrade
  # to online (§6.5).
  postgresMajors = [
    postgresql
    pkgs.postgresql_18
  ];

  # The image's Postgres settings as one file, as the NixOS module writes
  # them, for a major other than the one its unit runs.
  postgresConf =
    let
      toStr =
        v:
        if true == v then
          "yes"
        else if false == v then
          "no"
        else if lib.isString v then
          "'${lib.replaceStrings [ "'" ] [ "''" ] v}'"
        else
          toString v;
    in
    pkgs.writeText "postgresql.conf" (
      lib.concatStringsSep "\n" (
        lib.mapAttrsToList (n: v: "${n} = ${toStr v}") (
          lib.filterAttrs (_: v: v != null) config.services.postgresql.settings
        )
      )
    );

  # machined owns the node's iroh key and config (§5.1) in a directory only root can write.
  nodeStateDir = "/var/lib/anastro-node";
  runDir = "/run/anastro";
  identitiesFile = "${cfg.stateDir}/identities.json";
  apiSocket = "/run/anastro-apid/api.sock";
  # machined forwards dwfs/1 streams to apid here (§13.10).
  dwfsSocket = "/run/anastro-apid/dwfs.sock";
  # Host agents' anastro/agent/1, forwarded by machined like api/1 (§2.3).
  agentSocket = "/run/anastro-apid/agent.sock";
  # machined dials host agents' anastro/host/1 for apid through it (§5.2).
  hostDialSocket = "/run/anastro/host-dial.sock";
  # machined pauses apid's writes through it at a Postgres cutover (§6.2).
  apidControlSocket = "/run/anastro-apid/control.sock";
  # keyd (§13.13): machined forwards dwfs-key/1 streams to the first, apid
  # asks the second for keys.
  keydSocket = "/run/anastro-keyd/dwfs-key.sock";
  keydAdminSocket = "/run/anastro-keyd/admin.sock";
  # apid's socket for the agents sidecar (§14.9): it mints thread tokens
  # there. Only apid and the sidecar's group can enter the directory.
  agentsApiDir = "/run/anastro-agents-api";
  # `local` stores (§12.1) live here: Postgres archives into the backups one;
  # apid and schedd (group anastro) create and use the workspaces one.
  objectsDir = "/var/lib/anastro-objects";
  # A `garage` workspaces store's metadata and data, on a storage node's
  # objects_disk if it has one (§12.5).
  garageDir = "/var/lib/anastro-garage";
  garage = pkgs.garage_2;
  garageAdminLoopbackCheck = pkgs.writeShellScript "garage-admin-loopback-check" ''
    set -eu
    config=${runDir}/garage/garage.toml
    count=0
    if [ -f "$config" ]; then
      count=$(${lib.getExe pkgs.gnugrep} -Ec '^[[:space:]]*api_bind_addr = "127\.0\.0\.1:3903"$' "$config" || true)
    fi
    if [ "$count" -ne 1 ]; then
      echo "refusing to start Garage: admin API must bind exactly once to 127.0.0.1:3903" >&2
      exit 1
    fi
  '';

  anastrod = lib.getExe' cfg.package "anastrod";

  # Patroni for etcd3 and Postgres only (not Consul, ZooKeeper, Kubernetes or
  # Raft), and ydiff (patronictl's diffs) without the git, Mercurial,
  # Subversion and Perforce it would call.
  patroni =
    (pkgs.patroni.override {
      extras = [
        "psycopg2"
        "etcd3"
      ];
      python3Packages = pkgs.python3Packages // {
        ydiff = pkgs.python3Packages.ydiff.overridePythonAttrs {
          patchPhase = ''
            substituteInPlace ydiff.py --replace-fail "['less'" "['${lib.getExe pkgs.less}'"
          '';
          doCheck = false;
        };
      };
    }).overridePythonAttrs
      (old: {
        dependencies = lib.filter (d: (d.pname or "") != "py-consul") old.dependencies;
        pythonRemoveDeps = [ "py-consul" ];
        doCheck = false;
        doInstallCheck = false;
      });

  # The etcd server alone: etcdctl and etcdutl are twice its size again.
  etcd = pkgs.runCommand "etcd-server-${pkgs.etcd.version}" { meta.mainProgram = "etcd"; } ''
    mkdir -p $out/bin
    cp ${lib.getExe' pkgs.etcd "etcd"} $out/bin/
  '';

  # WAL-G with the environment machined renders from the node's config (§7.2).
  # Postgres archives through it; with backups off, WAL is dropped rather than
  # kept until it fills the disk. The other instance of a major upgrade
  # (§6.5) names an environment of its own in ANASTRO_WALG_ENV.
  walgEnv = "/run/anastro-backup/walg.env";
  walg = pkgs.writeShellScriptBin "anastro-walg" ''
    env=''${ANASTRO_WALG_ENV:-${walgEnv}}
    if [ ! -r "$env" ]; then
      echo "anastro-walg: $env isn't written yet (machined)" >&2
      exit 1
    fi
    set -a
    . "$env"
    set +a
    if [ "''${ANASTRO_BACKUP:-}" = off ]; then
      [ "$1" = wal-push ] && exit 0
      echo "anastro-walg: backups are off (backup.enabled)" >&2
      exit 1
    fi
    exec ${lib.getExe pkgs.wal-g} "$@"
  '';

  # Patroni runs it once, on the node that bootstraps the cluster: after
  # initdb, or after restoring a backup, which has both already.
  postBootstrap = pkgs.writeShellScript "anastro-post-bootstrap" ''
    set -eu
    ${lib.getExe' postgresql "psql"} "$1" -v ON_ERROR_STOP=1 -v pw="$ANASTRO_DB_PASSWORD" <<'SQL'
    SELECT 'CREATE ROLE anastro LOGIN' WHERE NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'anastro') \gexec
    ALTER ROLE anastro LOGIN PASSWORD :'pw';
    SELECT 'CREATE DATABASE anastro OWNER anastro' WHERE NOT EXISTS (SELECT FROM pg_database WHERE datname = 'anastro') \gexec
    SQL
  '';

  # A Patroni cluster's unit; machined renders its config into ${runDir}/<name>.
  patroniUnit = name: description: {
    inherit description;
    wants = [
      "etcd.service"
      "network-online.target"
    ];
    after = [
      "etcd.service"
      "network-online.target"
    ];
    unitConfig.StartLimitIntervalSec = 0;
    serviceConfig = {
      ExecStart = "${lib.getExe patroni} ${runDir}/${name}/patroni.yml";
      # Passwords: rendered by machined from the secrets directory.
      EnvironmentFile = "${runDir}/patroni/patroni.env";
      ExecReload = "${pkgs.coreutils}/bin/kill -s HUP $MAINPID";
      KillMode = "process";
      User = "patroni";
      Group = "patroni";
      Restart = "always";
      RestartSec = 2;
      TimeoutSec = 30;
      RuntimeDirectory = name;
      StateDirectory = "patroni";
      StateDirectoryMode = "0750";
    };
  };

  hardening = {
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
    RestrictNamespaces = true;
    RestrictRealtime = true;
    SystemCallArchitectures = "native";
  };
in
{
  imports = [
    (lib.mkRemovedOptionModule [ "services" "anastro" "opCli" ] ''
      opd reaches 1Password through its SDK (services.anastro.opSdkPackage),
      which the image ships; the 1Password CLI is no longer used.
    '')
  ];

  options.services.anastro = {
    enable = mkEnableOption "an Anastro control-plane node";

    package = mkOption {
      type = types.package;
      default = pkgs.callPackage ../package.nix { };
      defaultText = lib.literalExpression "pkgs.callPackage ./nix/package.nix { }";
      description = "Package providing `anastrod` and `anastroctl`.";
    };

    stateDir = mkOption {
      type = types.str;
      default = "/var/lib/anastro";
    };

    guestBase = mkOption {
      type = types.package;
      default = (import ../guest { inherit pkgs; }).base;
      defaultText = lib.literalExpression "(import ./nix/guest { inherit pkgs; }).base";
      description = ''
        The base guest image machines boot (§14.2): `kernel`, `rootfs.img`
        and `cmdline`, at /etc/anastro/guest-base for the host agent.
      '';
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
        Holds one endpoint ID (`anastroctl account device id`). While the cluster has no
        users, that device becomes the first cluster admin (§18.3). `machined`
        writes it for `anastroctl cluster bootstrap` (or root does); `apid` only reads
        it, and ignores it once any user exists.
      '';
    };

    secretsDir = mkOption {
      type = types.str;
      default = "/run/anastro-secrets";
      description = ''
        Where machined unseals the node's secrets, one file per path
        (`secret:a/b` is `a/b`), for it alone to read. They arrive with
        `anastroctl cluster unseal` and are kept sealed with systemd-creds under
        ${nodeStateDir}/secrets (§8).
      '';
    };

    agentsPackage = mkOption {
      type = types.package;
      default = pkgs.callPackage ../agents.nix { };
      defaultText = lib.literalExpression "pkgs.callPackage ./nix/agents.nix { }";
      description = "The Pi Durable sidecar (`anastro-agents`, §14.9), with the Node it runs on.";
    };

    opSdkPackage = mkOption {
      type = types.package;
      default = pkgs.callPackage ../op-sdk.nix { nodejs = cfg.agentsPackage.nodejs; };
      defaultText = lib.literalExpression "pkgs.callPackage ./nix/op-sdk.nix { }";
      description = ''
        `anastro-op-sdk`: 1Password's JavaScript SDK, which `opd` reads and
        writes 1Password through with each org's service account token
        (§19.4), unless `connect_url` names a Connect server.
      '';
    };

    irohListen = mkOption {
      type = types.str;
      default = "0.0.0.0:7444";
      description = "UDP address of the node's iroh endpoint, owned by machined (§5.2, §11.1).";
    };

    guestImage = mkOption {
      type = types.nullOr types.path;
      default = "/etc/anastro/guest-base";
      description = ''
        The directory the host agent boots machines from (§14): `kernel`,
        `rootfs.img` (attached read-only), and optionally `initrd` and
        `cmdline`. Defaults to `guestBase`. Without it, a worker node's host
        agent runs but can't start machines.
      '';
    };

    nix = mkOption {
      type = types.nullOr types.package;
      default = pkgs.nix;
      defaultText = lib.literalExpression "pkgs.nix";
      description = ''
        The `nix` a worker node's host agent fetches machines' Nix
        environments with (§14.2), from `[machines.nix] substituters` into a
        store of its own on vm_disk. Null: machines boot the base image only.
      '';
    };

    apid = {
      listen = mkOption {
        type = types.str;
        default = "127.0.0.1:7443";
      };
      uiDir = mkOption {
        type = types.nullOr types.str;
        default = null;
        description = "Serve the web UI from this directory instead of the one built into anastrod (development).";
      };
    };
  };

  config = mkIf cfg.enable {
    environment.systemPackages = [
      cfg.package
      walg
      patroni
      etcd
      postgresql
      # The worker stack is in every image: converged mode is config (§2.3).
      pkgs.cloud-hypervisor
      pkgs.openssl
    ];
    environment.variables.PATRONICTL_CONFIG_FILE = "${runDir}/patroni/patroni.yml";
    environment.etc."anastro/guest-base".source = cfg.guestBase;

    # iroh is outbound/hole-punched but must be reachable directly (§11.1). The
    # cluster's own ports are open to network.private.cidr only: machined marks
    # those packets from the config, and this accepts them.
    networking.nftables.enable = true;

    # DHCP on every interface until machined renders node.network.interfaces
    # into /run/systemd/network, whose files sort first (§3). Online as soon
    # as any interface is, so an unplugged port doesn't stall boot.
    networking.useNetworkd = true;
    networking.useDHCP = true;
    systemd.network.wait-online.anyInterface = true;
    # 7445: a worker node's host agent (anastro/host/1).
    networking.firewall.allowedUDPPorts = [
      7444
      7445
    ];
    networking.firewall.extraInputRules = "meta mark 0x414e accept";

    users.users.anastro = {
      isSystemUser = true;
      group = "anastro";
      home = cfg.stateDir;
    };
    users.groups.anastro = { };
    users.users.anastro-keyd = {
      isSystemUser = true;
      group = "anastro-keyd";
    };
    users.groups.anastro-keyd = { };
    users.users.anastro-secretd = {
      isSystemUser = true;
      group = "anastro-secretd";
    };
    users.groups.anastro-secretd = { };
    users.users.anastro-opd = {
      isSystemUser = true;
      group = "anastro-opd";
    };
    users.groups.anastro-opd = { };
    users.users.anastro-agents = {
      isSystemUser = true;
      group = "anastro-agents";
    };
    users.groups.anastro-agents = { };
    users.users.patroni = {
      isSystemUser = true;
      group = "patroni";
      home = "/var/lib/patroni";
    };
    users.groups.patroni = { };
    users.users.etcd = {
      isSystemUser = true;
      group = "etcd";
    };
    users.groups.etcd = { };
    # Cloud Hypervisor runs as it, not root (§2.3).
    users.users.anastro-vm = {
      isSystemUser = true;
      group = "anastro-vm";
      extraGroups = [ "kvm" ];
    };
    users.groups.anastro-vm = { };
    # Nix evaluates machine-controlled flakes in a transient, sandboxed unit
    # as this account. It has no supplementary groups or persistent home.
    users.users.anastro-nix-eval = {
      isSystemUser = true;
      group = "anastro-nix-eval";
    };
    users.groups.anastro-nix-eval = { };
    users.users.garage = {
      isSystemUser = true;
      group = "garage";
    };
    users.groups.garage = { };
    users.users.anastro-objects = {
      isSystemUser = true;
      group = "anastro-objects";
    };
    users.groups.anastro-objects = { };

    systemd.tmpfiles.rules = [
      "d ${cfg.stateDir} 0750 anastro anastro -"
      "d ${builtins.dirOf cfg.enrolledFile} 0755 anastro anastro -"
      "d ${objectsDir} 0775 root anastro -"
      # What others write there stays group anastro's: dwfsd (root) uploads
      # a `local` workspaces store's packs, which schedd's GC deletes.
      "A+ ${objectsDir} - - - - group:anastro:rwx,default:group:anastro:rwx"
      "d ${agentsApiDir} 0750 anastro anastro-agents -"
      "d ${garageDir} 0750 garage garage -"
      # Machines' memory is shared memory (virtio-fs needs it): with huge
      # pages it's mapped in 2 MiB rather than 4 KiB, which Cloud Hypervisor
      # asks for and the default `never` refuses. In 4 KiB pages a guest's
      # filesystem-heavy work (Nix unpacking a source tree) runs many times
      # slower, by far the most under nested virtualization.
      "w /sys/kernel/mm/transparent_hugepage/shmem_enabled - - - - advise"
    ];

    # Patroni stops Postgres if it can't keep the watchdog fed (§6.1); dwfsd
    # mounts workspaces with FUSE (§13.15); the egress proxy reads machines'
    # QUIC handshakes from a netfilter queue, from a unit that can't load
    # modules itself.
    boot.kernelModules = [
      "softdog"
      "fuse"
      "nfnetlink_queue"
      "vfio-pci"
      "vfio_iommu_type1"
    ];
    services.udev.extraRules = ''
      KERNEL=="watchdog", OWNER="patroni", GROUP="patroni", MODE="0600"
      SUBSYSTEM=="vfio", GROUP="kvm", MODE="0660"
    '';

    # §2.1: the node API, and the node's iroh endpoint. Root: it renders the
    # services' settings, starts them, and will apply upgrades.
    systemd.services.anastro-machined = {
      description = "Anastro node API (machined)";
      wantedBy = [ "multi-user.target" ];
      wants = [ "network-online.target" ];
      after = [
        "network-online.target"
        "nftables.service"
      ];
      path = [
        config.systemd.package
        pkgs.util-linux
        pkgs.nftables
        pkgs.iproute2
        postgresql
        # The node's hardware report and benchmarks (§2.4).
        pkgs.dmidecode
        pkgs.smartmontools
        pkgs.fio
        pkgs.pciutils
      ];
      environment = {
        ANASTRO_IROH_LISTEN = cfg.irohListen;
        ANASTRO_IROH_KEY = "${nodeStateDir}/iroh.key";
        ANASTRO_CONFIG_STATE = "${nodeStateDir}/config.json";
        ANASTRO_IDENTITIES_FILE = identitiesFile;
        ANASTRO_API_SOCKET = apiSocket;
        ANASTRO_DWFS_SOCKET = dwfsSocket;
        ANASTRO_AGENT_SOCKET = agentSocket;
        ANASTRO_HOST_DIAL_SOCKET = hostDialSocket;
        ANASTRO_APID_CONTROL_SOCKET = apidControlSocket;
        ANASTRO_KEYD_FORWARD_SOCKET = keydSocket;
        ANASTRO_MANAGE_SERVICES = "true";
        ANASTRO_RUN_DIR = runDir;
        ANASTRO_SECRETS_DIR = cfg.secretsDir;
        ANASTRO_POSTGRES_BIN = "${postgresql}/bin";
        ANASTRO_POSTGRES_MAJORS = lib.concatMapStringsSep "," (
          p: "${lib.versions.major p.version}=${p}/bin"
        ) postgresMajors;
        ANASTRO_POSTGRES_CONF = "${postgresConf}";
        ANASTRO_POST_BOOTSTRAP = "${postBootstrap}";
        ANASTRO_WALG = lib.getExe walg;
        ANASTRO_SYSUPDATE = "${config.systemd.package}/lib/systemd/systemd-sysupdate";
        # `anastroctl cluster bootstrap` names the first admin through machined (§18.3).
        ANASTRO_BOOTSTRAP_ADMIN_FILE = cfg.bootstrapAdminFile;
        # What `anastroctl node reset` erases besides machined's own directory
        # (all but the node's key) and the secrets (§9.4): what apid keeps,
        # `local` stores, and the services' data.
        ANASTRO_RESET_ERASE = lib.concatStringsSep "," (
          [
            cfg.stateDir
            (builtins.dirOf cfg.enrolledFile)
            objectsDir
            "/var/lib/etcd"
            "/var/lib/patroni"
            "/var/lib/postgresql"
            # Machines' disks (§2.3), and the capped image without vm_disk.
            "/var/lib/anastro-vms"
            "/var/lib/anastro-vms.img"
            garageDir
          ]
          ++ lib.optional (lib.hasPrefix "/var/" cfg.bootstrapAdminFile) cfg.bootstrapAdminFile
        );
        RUST_LOG = "info";
      };
      # It serves the node API: never left down for restarting too often.
      startLimitIntervalSec = 0;
      serviceConfig = {
        ExecStart = "${anastrod} machined";
        Restart = "always";
        RestartSec = 1;
        StateDirectory = "anastro-node";
        StateDirectoryMode = "0755";
        ProtectHome = true;
        PrivateTmp = true;
      };
    };

    # Everything below is dormant: machined starts it from the node's config.

    systemd.services.anastro-apid = {
      description = "Anastro cluster API (apid)";
      wants = [ "network-online.target" ];
      after = [
        "network-online.target"
        "patroni.service"
        "postgresql.service"
      ];
      # Keep retrying while Postgres elects a primary.
      unitConfig.StartLimitIntervalSec = 0;
      environment = {
        ANASTRO_LISTEN = cfg.apid.listen;
        ANASTRO_API_SOCKET = apiSocket;
        ANASTRO_DWFS_SOCKET = dwfsSocket;
        ANASTRO_AGENT_SOCKET = agentSocket;
        ANASTRO_HOST_DIAL_SOCKET = hostDialSocket;
        ANASTRO_CONTROL_SOCKET = apidControlSocket;
        ANASTRO_NODE_ID_FILE = "${nodeStateDir}/iroh.id";
        # The signed config's endpoints vouch for worker nodes' host agents.
        ANASTRO_NODE_CONFIG = "${nodeStateDir}/config.json";
        ANASTRO_IDENTITIES_FILE = identitiesFile;
        ANASTRO_BOOTSTRAP_ADMIN_FILE = cfg.bootstrapAdminFile;
        ANASTRO_RELAY_ENROLLED = cfg.enrolledFile;
        ANASTRO_RELAY_DENIED = "${cfg.enrolledFile}.denied";
        RUST_LOG = "info";
      }
      // lib.optionalAttrs (cfg.apid.uiDir != null) { ANASTRO_UI_DIR = cfg.apid.uiDir; };
      serviceConfig = hardening // {
        ExecStart = "${anastrod} apid";
        # Node name and database: rendered by machined.
        EnvironmentFile = "${runDir}/apid/apid.env";
        User = "anastro";
        Group = "anastro";
        Restart = "always";
        RestartSec = 2;
        # Only machined (root) can reach the sockets: whoever can connect to
        # one may claim to be any iroh peer, or pause the API's writes.
        RuntimeDirectory = "anastro-apid";
        RuntimeDirectoryMode = "0700";
        ReadWritePaths = [
          cfg.stateDir
          (builtins.dirOf cfg.enrolledFile)
          agentsApiDir
          objectsDir
        ];
        RestrictAddressFamilies = [
          "AF_INET"
          "AF_INET6"
          "AF_UNIX"
        ];
        # opd's socket (§19.4), secretd's (§8.2), and keyd's admin socket,
        # for `cluster bundle rekey --dwfs-root` and org shreds (§13.13).
        SupplementaryGroups = [
          "anastro-opd"
          "anastro-secretd"
          "anastro-keyd"
        ];
      };
    };

    # §19.4: the 1Password resolver. machined starts it with
    # [integrations.onepassword] on and gives it onepassword/kek as a
    # credential (a drop-in it renders, with connect_url). It keeps no state,
    # and only apid's group reaches its socket.
    systemd.services.anastro-opd = {
      description = "Anastro 1Password resolver (opd)";
      after = [ "network-online.target" ];
      wants = [ "network-online.target" ];
      unitConfig.StartLimitIntervalSec = 0;
      environment = {
        ANASTRO_OPD_SOCKET = "/run/anastro-opd/opd.sock";
        ANASTRO_OPD_SDK_SOCKET = "/run/anastro-op-sdk/op-sdk.sock";
        RUST_LOG = "info";
      };
      serviceConfig = hardening // {
        ExecStart = "${anastrod} opd";
        User = "anastro-opd";
        Group = "anastro-opd";
        Restart = "always";
        RestartSec = 2;
        RuntimeDirectory = "anastro-opd";
        RuntimeDirectoryMode = "0750";
        LimitCORE = 0;
        MemorySwapMax = 0;
        ProtectProc = "invisible";
        ProcSubset = "pid";
        UMask = "0077";
        RestrictAddressFamilies = [
          "AF_UNIX"
          "AF_INET"
          "AF_INET6"
        ];
        SystemCallFilter = [
          "@system-service"
          "~@privileged"
        ];
      };
    };

    # §19.4: 1Password's SDK for opd, without a Connect server. machined starts
    # the socket, which only opd's user can connect to; the first connection
    # starts the helper. Its core is WebAssembly, which needs memory both
    # writable and executable, so it runs apart from opd's key: a dynamic
    # user, no state, no credentials, a service account token per request.
    systemd.sockets.anastro-op-sdk = {
      description = "Anastro 1Password SDK helper socket (anastro-op-sdk)";
      listenStreams = [ "/run/anastro-op-sdk/op-sdk.sock" ];
      socketConfig = {
        SocketUser = "anastro-opd";
        SocketGroup = "anastro-opd";
        SocketMode = "0600";
        DirectoryMode = "0755";
      };
    };
    systemd.services.anastro-op-sdk = {
      description = "Anastro 1Password SDK helper (anastro-op-sdk)";
      after = [ "network-online.target" ];
      wants = [ "network-online.target" ];
      requires = [ "anastro-op-sdk.socket" ];
      unitConfig.StartLimitIntervalSec = 0;
      environment = {
        ANASTRO_VERSION = cfg.package.version or "dev";
        NODE_ENV = "production";
      };
      serviceConfig = (builtins.removeAttrs hardening [ "MemoryDenyWriteExecute" ]) // {
        ExecStart = lib.getExe cfg.opSdkPackage;
        DynamicUser = true;
        Restart = "always";
        RestartSec = 2;
        LimitCORE = 0;
        MemorySwapMax = 0;
        ProtectProc = "invisible";
        ProcSubset = "pid";
        UMask = "0077";
        RestrictAddressFamilies = [
          "AF_UNIX"
          "AF_INET"
          "AF_INET6"
        ];
        SystemCallFilter = [
          "@system-service"
          "~@privileged"
        ];
      };
    };

    # §14.9: the Pi Durable sidecar, when the config turns threads on. It
    # talks to apid on this node (loopback and its socket) and to Postgres,
    # in a slice of its own so busy threads can't starve Postgres. No
    # MemoryDenyWriteExecute: Node's JIT writes code.
    systemd.slices.anastro-agents = {
      description = "Anastro agents sidecar";
      sliceConfig = {
        CPUWeight = 50;
        MemoryHigh = "60%";
        MemoryMax = "70%";
      };
    };
    systemd.services.anastro-agents = {
      description = "Anastro agents sidecar (Pi Durable)";
      after = [
        "network-online.target"
        "anastro-apid.service"
      ];
      wants = [ "network-online.target" ];
      unitConfig.StartLimitIntervalSec = 0;
      environment.ANASTRO_APID_URL = "http://${cfg.apid.listen}";
      serviceConfig = builtins.removeAttrs hardening [ "MemoryDenyWriteExecute" ] // {
        ExecStart = lib.getExe cfg.agentsPackage;
        # Database, listen address and apid's socket: rendered by machined.
        EnvironmentFile = "${runDir}/agents/agents.env";
        User = "anastro-agents";
        Group = "anastro-agents";
        Slice = "anastro-agents.slice";
        Restart = "always";
        RestartSec = 2;
        # SIGTERM releases its leases so another node takes its threads at once.
        TimeoutStopSec = 15;
        RestrictAddressFamilies = [
          "AF_INET"
          "AF_INET6"
          "AF_UNIX"
        ];
      };
    };

    # §2.1: scheduler and reconcilers. Every control-plane node runs one; the
    # one holding the advisory lock leads.
    systemd.services.anastro-schedd = {
      description = "Anastro scheduler (schedd)";
      wants = [ "network-online.target" ];
      after = [
        "network-online.target"
        "anastro-apid.service"
      ];
      unitConfig.StartLimitIntervalSec = 0;
      environment.RUST_LOG = "info";
      serviceConfig = hardening // {
        ExecStart = "${anastrod} schedd";
        # Database and [machines]: rendered by machined.
        EnvironmentFile = "${runDir}/schedd/schedd.env";
        User = "anastro";
        Group = "anastro";
        Restart = "always";
        RestartSec = 2;
        RestrictAddressFamilies = [
          "AF_INET"
          "AF_INET6"
          "AF_UNIX"
        ];
        # keyd's admin socket: new wrapped keys and org shreds (§13.13).
        SupplementaryGroups = [ "anastro-keyd" ];
        # A `local` workspaces store, which GC collects (§13.12).
        ReadWritePaths = [ objectsDir ];
      };
    };

    # §13.13: the built-in DWFS key provider. machined starts it with the
    # filesystem on and provider = "builtin", and gives it the DWFS root key
    # and the lease signing key as credentials (a drop-in it renders, with
    # the database in HA mode). Locked memory, no core dumps, and no network
    # but the database's (§16.1): runners reach it through machined's
    # endpoint and a socket only root can use.
    systemd.services.anastro-keyd = {
      description = "Anastro DWFS key provider (keyd)";
      after = [
        "postgresql.service"
        "patroni.service"
        "anastro-apid.service"
      ];
      unitConfig.StartLimitIntervalSec = 0;
      environment = {
        ANASTRO_KEYD_SOCKET = keydSocket;
        ANASTRO_KEYD_ADMIN_SOCKET = keydAdminSocket;
        RUST_LOG = "info";
      };
      serviceConfig = hardening // {
        ExecStart = "${anastrod} keyd";
        User = "anastro-keyd";
        Group = "anastro-keyd";
        Restart = "always";
        RestartSec = 2;
        RuntimeDirectory = "anastro-keyd";
        RuntimeDirectoryMode = "0750";
        LimitMEMLOCK = "infinity";
        LimitCORE = 0;
        MemorySwapMax = 0;
        ProtectProc = "invisible";
        ProcSubset = "pid";
        UMask = "0077";
        # Under Patroni the drop-in allows the private network too.
        IPAddressDeny = "any";
        IPAddressAllow = [ "localhost" ];
        RestrictAddressFamilies = [
          "AF_UNIX"
          "AF_INET"
          "AF_INET6"
        ];
        SystemCallFilter = [
          "@system-service"
          "~@privileged"
        ];
      };
    };

    # §8.2: the cluster secret store. machined starts it on a control-plane
    # node with [secrets] store on and the KEK, and gives it the KEK as a
    # credential (a drop-in it renders, with the database in HA mode).
    # Locked memory, no core dumps, and no network but the database's
    # (§16.1); only root and its group, which apid's user is in, reach its
    # socket.
    systemd.services.anastro-secretd = {
      description = "Anastro cluster secret store (secretd)";
      after = [
        "postgresql.service"
        "patroni.service"
        "anastro-apid.service"
      ];
      unitConfig.StartLimitIntervalSec = 0;
      environment = {
        ANASTRO_SECRETD_SOCKET = "/run/anastro-secretd/secretd.sock";
        RUST_LOG = "info";
      };
      serviceConfig = hardening // {
        ExecStart = "${anastrod} secretd";
        User = "anastro-secretd";
        Group = "anastro-secretd";
        Restart = "always";
        RestartSec = 2;
        RuntimeDirectory = "anastro-secretd";
        RuntimeDirectoryMode = "0750";
        LimitMEMLOCK = "infinity";
        LimitCORE = 0;
        MemorySwapMax = 0;
        ProtectProc = "invisible";
        ProcSubset = "pid";
        UMask = "0077";
        # Under Patroni the drop-in allows the private network too.
        IPAddressDeny = "any";
        IPAddressAllow = [ "localhost" ];
        RestrictAddressFamilies = [
          "AF_UNIX"
          "AF_INET"
          "AF_INET6"
        ];
        SystemCallFilter = [
          "@system-service"
          "~@privileged"
        ];
      };
    };

    # §11.3: this node's relay, for enrolled endpoints only. cloudflared routes
    # node.iroh.relay_url here over the private network; it terminates TLS.
    systemd.services.anastro-relay = {
      description = "Anastro iroh relay";
      after = [ "network-online.target" ];
      wants = [ "network-online.target" ];
      environment = {
        ANASTRO_IROH_ENROLLED = cfg.enrolledFile;
        ANASTRO_RELAY_DENIED = "${cfg.enrolledFile}.denied";
        RUST_LOG = "info";
      };
      serviceConfig = hardening // {
        ExecStart = "${anastrod} relay";
        # Listen address, and (in a drop-in) the private network: rendered by machined.
        EnvironmentFile = "${runDir}/relay.env";
        # No keys, no state, no database: an internet-facing process gets nothing to steal.
        DynamicUser = true;
        Restart = "always";
        RestartSec = 1;
        IPAddressDeny = "any";
        IPAddressAllow = [ "localhost" ];
        ProtectProc = "invisible";
        ProcSubset = "pid";
        RestrictAddressFamilies = [
          "AF_INET"
          "AF_INET6"
        ];
        SystemCallFilter = [
          "@system-service"
          "~@privileged"
        ];
      };
    };

    # §11.5: the Cloudflare tunnel's connector, with [cloudflare] enabled.
    # machined renders its config (a locally managed tunnel: the ingress is the
    # hooks hostname and each control-plane relay, then a 404), gives it the
    # tunnel's credentials as a systemd credential, starts it, and stops it
    # while the hooks listener fails /healthz. Its own user, which the node's
    # firewall table limits to Cloudflare's edge and exactly that ingress.
    users.users.anastro-cloudflared = {
      isSystemUser = true;
      group = "anastro-cloudflared";
    };
    users.groups.anastro-cloudflared = { };
    systemd.services.anastro-cloudflared = {
      description = "Anastro Cloudflare tunnel connector";
      after = [ "network-online.target" ];
      wants = [ "network-online.target" ];
      unitConfig.StartLimitIntervalSec = 0;
      serviceConfig = hardening // {
        ExecStart = "${pkgs.cloudflared}/bin/cloudflared tunnel --no-autoupdate --config ${runDir}/cloudflared.yml run";
        User = "anastro-cloudflared";
        Group = "anastro-cloudflared";
        Restart = "always";
        RestartSec = 2;
        ProtectProc = "invisible";
        ProcSubset = "pid";
        RestrictAddressFamilies = [
          "AF_INET"
          "AF_INET6"
          "AF_UNIX"
        ];
        SystemCallFilter = [
          "@system-service"
          "~@privileged"
        ];
      };
    };

    # §2.3: machines, and the host agent that runs them. machined caps it from
    # node.worker.max_cpu/max_memory in a drop-in.
    systemd.slices.workloads.description = "Anastro machines";

    # A worker node's host agent (§2.3). Root: it makes taps, the machines'
    # firewall and transient units. Each machine's cloud-hypervisor and
    # virtiofsd are units of their own in workloads.slice, so they outlive
    # it, and a restarted host agent adopts them.
    systemd.services.anastro-hostagent = {
      description = "Anastro host agent";
      wants = [ "network-online.target" ];
      # Stopped before dwfsd, which still checkpoints and unmounts the
      # workspaces of machines it saves as the host goes down (§9.6).
      after = [
        "network-online.target"
        "nftables.service"
        "anastro-dwfsd.service"
      ];
      unitConfig.StartLimitIntervalSec = 0;
      path = [
        config.systemd.package
        pkgs.iproute2
        pkgs.nftables
        pkgs.e2fsprogs
        pkgs.util-linux
        pkgs.coreutils
        # sh: the locked mount namespace's helper, under unshare (§2.3).
        pkgs.bash
        # ECC, for the capabilities it derives (§2.4).
        pkgs.dmidecode
      ];
      environment = {
        ANASTRO_CLOUD_HYPERVISOR = lib.getExe' pkgs.cloud-hypervisor "cloud-hypervisor";
        ANASTRO_VIRTIOFSD = lib.getExe pkgs.virtiofsd;
        ANASTRO_VM_USER = "anastro-vm";
        RUST_LOG = "info";
      }
      // lib.optionalAttrs (cfg.guestImage != null) { ANASTRO_GUEST_IMAGE = "${cfg.guestImage}"; }
      // lib.optionalAttrs (cfg.nix != null) {
        # Nix environments (§14.2): fetched into a store on vm_disk, no daemon.
        ANASTRO_NIX = lib.getExe cfg.nix;
        NIX_SSL_CERT_FILE = "/etc/ssl/certs/ca-certificates.crt";
      };
      serviceConfig = {
        ExecStart = "${anastrod} hostagent";
        # Saving every machine's memory to vm_disk at a reboot.
        TimeoutStopSec = 300;
        # vm_disk and the caps: rendered by machined.
        EnvironmentFile = "${runDir}/hostagent.env";
        Slice = "workloads.slice";
        Restart = "always";
        RestartSec = 2;
        # Its key; machined reads the endpoint ID next to it.
        StateDirectory = "anastro-hostagent";
        StateDirectoryMode = "0755";
        # No mount namespace of its own (PrivateTmp, ProtectHome): the
        # machines' units must see what it mounts at /var/lib/anastro-vms.
      };
    };

    # The machines' egress proxy and package firewall (docs/package-firewall.md),
    # beside the host agent on a worker with [machines.package_firewall] on
    # (machined starts it). Its own unit, so a host agent restart leaves
    # machines' connections be. Root, for what the host agent writes in its
    # state directory (the machines and their CAs, root's alone); it listens
    # on the bridge's address, which the host agent makes. CAP_NET_ADMIN and
    # netlink alone, for the netfilter queue of machines' QUIC handshakes.
    systemd.services.anastro-egress = {
      description = "Anastro egress proxy";
      wants = [ "network-online.target" ];
      after = [ "network-online.target" ];
      unitConfig.StartLimitIntervalSec = 0;
      environment.RUST_LOG = "info";
      serviceConfig = hardening // {
        ExecStart = "${anastrod} egress";
        CapabilityBoundingSet = [ "CAP_NET_ADMIN" ];
        EnvironmentFile = "${runDir}/egress.env";
        Restart = "always";
        RestartSec = 2;
        # Two per machine connection.
        LimitNOFILE = 1048576;
        ProtectProc = "invisible";
        ProcSubset = "pid";
        RestrictAddressFamilies = [
          "AF_INET"
          "AF_INET6"
          "AF_NETLINK"
          "AF_UNIX"
        ];
        SystemCallFilter = [
          "@system-service"
          "~@privileged"
        ];
      };
    };

    # §13.2: the DWFS runner beside the host agent, on a worker with the
    # filesystem on (machined starts it). Root, for FUSE mounts, in the host's
    # mount namespace: virtiofsd shares the mounts from there, so nothing that
    # makes a namespace of its own (ProtectSystem, PrivateTmp, ReadWritePaths,
    # ...) is set. It holds unwrapped keys in memory: no core dumps or swap,
    # and only /dev/fuse among devices.
    systemd.services.anastro-dwfsd = {
      description = "Anastro DWFS runner (dwfsd)";
      wants = [ "network-online.target" ];
      after = [ "network-online.target" ];
      unitConfig.StartLimitIntervalSec = 0;
      # fusermount3, should mount(2) itself be refused.
      path = [ pkgs.fuse3 ];
      environment.RUST_LOG = "info";
      serviceConfig = {
        ExecStart = "${anastrod} dwfsd";
        Restart = "always";
        RestartSec = 2;
        # Its socket for the host agent; its state is on the machines' disk.
        RuntimeDirectory = "anastro-dwfsd";
        RuntimeDirectoryMode = "0700";
        # A data file stays open per dirty inode until it's synced.
        LimitNOFILE = 1048576;
        LimitCORE = 0;
        MemorySwapMax = 0;
        # It seals and commits each mount before it exits.
        TimeoutStopSec = 120;
        CapabilityBoundingSet = [
          "CAP_SYS_ADMIN"
          "CAP_DAC_OVERRIDE"
        ];
        DevicePolicy = "closed";
        DeviceAllow = [ "/dev/fuse rw" ];
        LockPersonality = true;
        MemoryDenyWriteExecute = true;
        NoNewPrivileges = true;
        RestrictNamespaces = true;
        RestrictRealtime = true;
        # Not RestrictSUIDSGID: under it systemd answers openat2 with ENOSYS
        # (it can't inspect open_how), and the workspace mount check opens
        # /proc with openat2 RESOLVE_NO_XDEV, so no workspace mounted.
        RestrictAddressFamilies = [
          "AF_UNIX"
          "AF_INET"
          "AF_INET6"
        ];
        SystemCallArchitectures = "native";
        SystemCallFilter = [
          "@system-service"
          "@mount"
        ];
      };
    };

    # Single mode: the stock Postgres. machined renders the settings that come
    # from the config into the included file.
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
      # The agents sidecar (§14.9), keyd (§13.13) and secretd (§8.2) log in
      # as apid's role, each from its own system user.
      identMap = ''
        anastro anastro anastro
        anastro anastro-agents anastro
        anastro anastro-keyd anastro
        anastro anastro-secretd anastro
        anastro anastro-objects anastro
      '';
      authentication = lib.mkBefore ''
        local anastro anastro peer map=anastro
        include_if_exists '${runDir}/postgresql-objects-hba.conf'
      '';
      settings = {
        archive_mode = "on";
        archive_timeout = 60;
        archive_command = "${lib.getExe walg} wal-push %p";
        # A major upgrade replicates logically into the new major (§6.5).
        wal_level = "logical";
        include_if_exists = "${runDir}/postgresql.conf";
      };
    };
    systemd.targets.postgresql.wantedBy = lib.mkForce [ ];
    systemd.services.postgresql.serviceConfig.ReadWritePaths = [ objectsDir ];
    systemd.services.postgresql.serviceConfig.ExecStartPost = lib.mkAfter [
      (pkgs.writeShellScript "anastro-postgresql-objects-password" ''
        credential="''${CREDENTIALS_DIRECTORY:-}/objects-db-password"
        if [ -r "$credential" ]; then
          password=$(cat "$credential")
          ${lib.getExe' postgresql "psql"} --dbname anastro --set=password="$password" \
            --command="alter role anastro password :'password'"
        fi
      '')
    ];

    # HA mode: etcd is Patroni's consensus store only (§2.1).
    # Peer identities are issued by the operator-held CA and unsealed before startup.
    systemd.services.etcd = {
      description = "etcd (Patroni's consensus store)";
      wants = [ "network-online.target" ];
      after = [ "network-online.target" ];
      serviceConfig = {
        Type = "notify";
        ExecStart = lib.getExe etcd;
        # machined writes etcd-join.env when the node joins a running
        # cluster with no etcd data of its own (§9.4).
        EnvironmentFile = [
          "${runDir}/etcd.env"
          "-${runDir}/etcd-join.env"
        ];
        User = "etcd";
        Group = "etcd";
        StateDirectory = "etcd";
        StateDirectoryMode = "0700";
        Restart = "always";
        RestartSec = 2;
        # Starting waits for quorum, which needs the other members up.
        TimeoutStartSec = "infinity";
        LimitNOFILE = 40000;
      };
    };

    # §12.5: a `garage` workspaces store on storage nodes: Garage, and the
    # gateway in front of it, which keeps the node's part of Garage in step.
    # objects_disk, formatted if empty and mounted for Garage: on its own and
    # unsandboxed, so the mount is the node's rather than inside Garage's
    # namespace, where its ReadWritePaths would hide it.
    systemd.services.anastro-garage-prepare = {
      description = "Garage's data directory on objects_disk";
      path = [
        pkgs.util-linux
        pkgs.e2fsprogs
        pkgs.coreutils
      ];
      environment.RUST_LOG = "info";
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
        ExecStart = "${anastrod} objects-prepare";
        # objects_disk: rendered by machined.
        EnvironmentFile = "${runDir}/objects/objects.env";
      };
    };
    systemd.services.anastro-garage = {
      description = "Garage (the in-cluster workspaces store)";
      requires = [ "anastro-garage-prepare.service" ];
      wants = [ "network-online.target" ];
      after = [
        "network-online.target"
        "anastro-garage-prepare.service"
      ];
      unitConfig.StartLimitIntervalSec = 0;
      environment = {
        RUST_LOG = "garage=info";
        # systemd hands credentials over 0440 in a directory only this
        # unit's user may enter; Garage takes anything but 0600 for
        # world-readable and refuses to start.
        GARAGE_ALLOW_WORLD_READABLE_SECRETS = "true";
      };
      serviceConfig = hardening // {
        ExecStartPre = [ garageAdminLoopbackCheck ];
        ExecStart = "${lib.getExe garage} -c ${runDir}/garage/garage.toml server";
        User = "garage";
        Group = "garage";
        ReadWritePaths = [ garageDir ];
        Restart = "always";
        RestartSec = 2;
        LimitNOFILE = 42000;
        RestrictAddressFamilies = [
          "AF_INET"
          "AF_INET6"
          "AF_UNIX"
        ];
      };
    };
    systemd.services.anastro-objects = {
      description = "Anastro gateway to Garage (objects)";
      wants = [ "anastro-garage.service" ];
      after = [ "anastro-garage.service" ];
      unitConfig.StartLimitIntervalSec = 0;
      # df, for the node's capacity in Garage's layout.
      path = [ pkgs.coreutils ];
      environment.RUST_LOG = "info";
      serviceConfig = hardening // {
        ExecStart = "${anastrod} objects";
        EnvironmentFile = "${runDir}/objects/objects.env";
        User = "anastro-objects";
        Group = "anastro-objects";
        # Its socket, which only machined (root) reaches: whoever does can
        # claim any peer.
        RuntimeDirectory = "anastro-objects";
        RuntimeDirectoryMode = "0700";
        Restart = "always";
        RestartSec = 2;
        RestrictAddressFamilies = [
          "AF_INET"
          "AF_INET6"
          "AF_UNIX"
        ];
      };
    };

    systemd.services.patroni = patroniUnit "patroni" "Patroni (high-availability Postgres)";
    # During a major upgrade, the other major's Patroni cluster beside it, on
    # 5433 (§6.5).
    systemd.services.patroni-other = patroniUnit "patroni-other" "Patroni (the other Postgres major, during an upgrade)";
  };
}
