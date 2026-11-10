# The KVM end-to-end lane's nodes (§16.3): the node image's services
# (nix/modules/anastro.nix) as a NixOS container, booted by systemd in Docker
# with /dev/kvm (Colima's nested virtualization). Every node of the lane boots
# this one system, named by its container's hostname: it takes its first
# config from /anastro-e2e/seeds/<hostname>.json, which e2e.sh signs and
# shares; with `dev`, it runs the anastrod and anastroctl e2e.sh puts there
# too, rather than the Nix package, so a change needs no image rebuild. On
# node1 runs RustFS too, the S3-compatible store (with STS) that holds the
# workspaces store (§12), on the lane's network so every node's dwfsd
# reaches it.
{
  config,
  lib,
  pkgs,
  dev,
  ...
}:

let
  shared = "/anastro-e2e";
  # The store's root credentials, also in repo/secrets.age as
  # storage/workspaces/*: publicly known, like the dev operator key.
  s3 = {
    endpoint = "http://127.0.0.1:9000";
    bucket = "workspaces";
    accessKey = "anastro-e2e";
    secretKey = "insecure-e2e-workspaces";
  };
  devPackage =
    pkgs.runCommand "anastro-e2e-dev"
      {
        outputs = [
          "out"
          "ctl"
        ];
        meta.mainProgram = "anastrod";
      }
      ''
        mkdir -p $out/bin $ctl/bin
        printf '#!${pkgs.runtimeShell}\nexec ${shared}/bin/anastrod "$@"\n' > $out/bin/anastrod
        printf '#!${pkgs.runtimeShell}\nexec ${shared}/bin/anastroctl "$@"\n' > $ctl/bin/anastroctl
        chmod +x $out/bin/anastrod $ctl/bin/anastroctl
      '';
in
{
  imports = [ ../modules/anastro.nix ];

  boot.isContainer = true;
  system.stateVersion = "25.11";
  # Docker names each container (--hostname): node1, node2.
  networking.hostName = "";

  services.anastro.enable = true;
  services.anastro.package = lib.mkIf dev devPackage;
  systemd.services.anastro-machined.environment.ANASTRO_CONFIG_SEED = "/run/anastro-e2e/seed.json";

  # The operator works from the node.
  environment.systemPackages = [
    config.services.anastro.package.ctl
    pkgs.jq
    pkgs.curl
    pkgs.s5cmd
  ];

  # node1's only: the store stands in for one outside the cluster, which
  # every node reaches at the same address (repo/anastro.toml).
  services.rustfs = {
    enable = true;
    settings.RUSTFS_ADDRESS = "0.0.0.0:9000";
    settings.RUSTFS_CONSOLE_ENABLE = "false";
    environmentFile = toString (
      pkgs.writeText "rustfs.env" ''
        RUSTFS_ACCESS_KEY=${s3.accessKey}
        RUSTFS_SECRET_KEY=${s3.secretKey}
      ''
    );
  };
  systemd.services.rustfs.unitConfig.ConditionHost = "node1";
  networking.firewall.allowedTCPPorts = [ 9000 ];
  # Its bucket, before machined starts anything that uses it.
  systemd.services.anastro-e2e-bucket = {
    unitConfig.ConditionHost = "node1";
    wantedBy = [ "multi-user.target" ];
    after = [ "rustfs.service" ];
    requires = [ "rustfs.service" ];
    before = [ "anastro-machined.service" ];
    path = [ pkgs.s5cmd ];
    environment = {
      AWS_ACCESS_KEY_ID = s3.accessKey;
      AWS_SECRET_ACCESS_KEY = s3.secretKey;
      AWS_REGION = "us-east-1";
    };
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
    };
    script = ''
      for _ in $(seq 60); do
        s5cmd --endpoint-url ${s3.endpoint} ls "s3://${s3.bucket}" >/dev/null 2>&1 && exit 0
        s5cmd --endpoint-url ${s3.endpoint} mb "s3://${s3.bucket}" && exit 0
        sleep 1
      done
      exit 1
    '';
  };

  # Docker owns eth0's address and /etc/resolv.conf: machined configures eth0
  # from the node file (the same address), and nothing else takes DHCP.
  networking.useDHCP = lib.mkForce false;
  # Without udev (and with /sys writable) networkd leaves every link
  # "pending", so network-online would wait out its two minutes.
  systemd.network.wait-online.enable = false;
  services.resolved.enable = false;
  nix.enable = false;
  documentation.enable = false;

  # Threads' model (test-threads.sh): an OpenAI-compatible server answering
  # from scripts in the messages, which the operator links as an API-key
  # account at a plain-http base URL, so apid has to allow one (§17.1).
  systemd.services.anastro-e2e-model = {
    # Where the gateway (apid) runs.
    unitConfig.ConditionHost = "node1";
    wantedBy = [ "multi-user.target" ];
    serviceConfig = {
      ExecStart = "${lib.getExe pkgs.bun} ${./fake-model.ts}";
      DynamicUser = true;
      Restart = "always";
    };
  };
  systemd.services.anastro-apid.environment.ANASTRO_INFERENCE_ALLOW_HTTP = "true";
  systemd.services.anastro-agents.environment.ANASTRO_AGENTS_DEFAULT_MODEL = "e2e";

  # A container has the kernel's boot ID, the same every boot: each boot gets
  # its own, so a rollout that reboots the node sees it come back.
  systemd.services.anastro-e2e-boot-id = {
    wantedBy = [ "multi-user.target" ];
    before = [ "anastro-machined.service" ];
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
    };
    script = ''
      cat /proc/sys/kernel/random/uuid > /run/anastro-e2e-boot-id
      ${pkgs.util-linux}/bin/mount --bind /run/anastro-e2e-boot-id /proc/sys/kernel/random/boot_id
    '';
  };

  # udev isn't in containers: /dev/kvm comes with the host's group, and
  # Cloud Hypervisor runs as anastro-vm, in group kvm (§2.3). And the node's
  # seed, by its hostname.
  systemd.services.anastro-e2e-devices = {
    wantedBy = [ "multi-user.target" ];
    before = [ "anastro-machined.service" ];
    serviceConfig.Type = "oneshot";
    script = ''
      chgrp kvm /dev/kvm
      chmod 0660 /dev/kvm
      mkdir -p /run/anastro-e2e
      cp ${shared}/seeds/"$(cat /proc/sys/kernel/hostname)".json /run/anastro-e2e/seed.json
    '';
  };
}
