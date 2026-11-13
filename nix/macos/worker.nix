# nix-darwin module for a dedicated Apple Silicon worker. Pin nodeKey's
# public endpoint in the cluster's signed node config before registration.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.anastro-tart-worker;
  state = "/var/lib/anastro-hostagent";
  # The ordinary Tart package disables Softnet. The worker runs as root and
  # requires its isolated network for every VM.
  tart = pkgs.tart.override { enableSoftnet = true; };
  args = [
    "${cfg.package}/bin/anastrod"
    "hostagent"
    "--state-dir"
    state
    "--proof"
    "${state}/proof.json"
    "--vm-dir"
    "/var/lib/anastro-vms"
    "--upstream-socket"
    "${state}/upstream.sock"
    "--dedicated-worker"
    "true"
    "--tart-image"
    cfg.image
    "--tart"
    "${tart}/bin/tart"
    "--tart-identity"
    cfg.identity
    "--tart-known-hosts"
    cfg.knownHosts
    "--node-key"
    cfg.nodeKey
    "--node-name"
    cfg.nodeName
    "--control-plane-file"
    cfg.controlPlaneFile
  ]
  ++ lib.concatMap (c: [
    "--capability"
    c
  ]) cfg.capabilities;
in
{
  options.services.anastro-tart-worker = {
    enable = lib.mkEnableOption "Anastro dedicated Tart worker";
    package = lib.mkOption { type = lib.types.package; };
    image = lib.mkOption {
      type = lib.types.str;
      description = "Provisioned local Tart macOS base image";
    };
    identity = lib.mkOption {
      type = lib.types.str;
      description = "Root SSH identity for guest VMs";
    };
    knownHosts = lib.mkOption {
      type = lib.types.str;
      description = "Pinned base image key under alias anastro-tart-guest";
    };
    nodeKey = lib.mkOption {
      type = lib.types.str;
      description = "Node key pinned in the cluster's signed config";
    };
    nodeName = lib.mkOption { type = lib.types.str; };
    controlPlaneFile = lib.mkOption {
      type = lib.types.str;
      description = "JSON ControlPlaneNode array";
    };
    capabilities = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
    };
  };
  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = pkgs.stdenv.hostPlatform.system == "aarch64-darwin";
        message = "Tart workers require Apple Silicon macOS";
      }
    ];
    environment.systemPackages = [
      cfg.package
      tart
    ];
    launchd.daemons.anastro-hostagent.serviceConfig = {
      ProgramArguments = args;
      KeepAlive = true;
      RunAtLoad = true;
      ThrottleInterval = 5;
      ExitTimeOut = 300;
      StandardOutPath = "/var/log/anastro-hostagent.log";
      StandardErrorPath = "/var/log/anastro-hostagent.log";
    };
  };
}
