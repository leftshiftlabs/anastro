# The KVM end-to-end lane's nodes (§16.3): the node image's services
# (nix/modules/anastro.nix) as a NixOS container, booted by systemd in Docker
# with /dev/kvm (Colima's nested virtualization). Every node of the lane boots
# this one system, named by its container's hostname: it takes its first
# config from /anastro-e2e/seeds/<hostname>.json, which e2e.sh signs and
# shares; with `dev`, it runs the anastrod and anastroctl e2e.sh puts there
# too, rather than the Nix package, so a change needs no image rebuild.
{
  config,
  lib,
  pkgs,
  dev,
  ...
}:

let
  shared = "/anastro-e2e";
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
  ];

  # Docker owns eth0's address and /etc/resolv.conf: machined configures eth0
  # from the node file (the same address), and nothing else takes DHCP.
  networking.useDHCP = lib.mkForce false;
  # Without udev (and with /sys writable) networkd leaves every link
  # "pending", so network-online would wait out its two minutes.
  systemd.network.wait-online.enable = false;
  services.resolved.enable = false;
  nix.enable = false;
  documentation.enable = false;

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
