# Dev-cluster additions (never in images or tests): run the anastrod binary that
# `just cluster deploy` cross-builds into .data/dev (shared at /anastro-dev),
# forward ports to the host, and allow passwordless root SSH from the host.
{
  config,
  lib,
  pkgs,
  ...
}:

let
  n = config.virtualisation.test.nodeNumber;
in
{
  services.anastro = {
    package = pkgs.runCommand "anastro-dev" { meta.mainProgram = "anastrod"; } ''
      mkdir -p $out/bin
      # The newest build cluster.sh shared (it names each by when it was
      # made): a glob reads the directory afresh, where a name it has seen
      # may still be the build before.
      for b in anastrod anastroctl; do
        printf '#!/bin/sh\nfor f in /anastro-dev/%s-*; do b=$f; done\nexec "$b" "$@"\n' "$b" > "$out/bin/$b"
        chmod +x "$out/bin/$b"
      done
    '';
    apid.listen = "0.0.0.0:7443";
    apid.uiDir = "/anastro-dev/ui";
    # Written by `just cluster up`: this machine's device key becomes the first admin.
    bootstrapAdminFile = "/anastro-dev/bootstrap-admin";
  };
  systemd.services.anastro-apid.unitConfig.RequiresMountsFor = "/anastro-dev";
  systemd.services.anastro-machined.unitConfig.RequiresMountsFor = "/anastro-dev";

  virtualisation.sharedDirectories.anastro-dev = {
    source = ''"$ANASTRO_DEV_DIR"'';
    target = "/anastro-dev";
  };

  # Host ports: ssh 2220+n, apid HTTP 8440+n, iroh UDP 7450+n (n = node number, 1-based in name order).
  virtualisation.forwardPorts = [
    {
      from = "host";
      host.address = "127.0.0.1";
      host.port = 2220 + n;
      guest.port = 22;
    }
    {
      from = "host";
      host.address = "127.0.0.1";
      host.port = 8440 + n;
      guest.port = 7443;
    }
    {
      from = "host";
      proto = "udp";
      host.address = "127.0.0.1";
      host.port = 7450 + n;
      guest.port = 7444;
    }
  ];
  networking.firewall.allowedTCPPorts = [
    22
    7443
  ];

  services.openssh = {
    enable = true;
    settings = {
      PermitRootLogin = "yes";
      PermitEmptyPasswords = "yes";
    };
  };
  security.pam.services.sshd.allowNullPassword = true;
  users.users.root = {
    hashedPassword = lib.mkForce "";
    hashedPasswordFile = lib.mkForce null;
  };
}
