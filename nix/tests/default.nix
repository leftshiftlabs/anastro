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
    # Starts in maintenance mode; the test applies its config by ticket.
    seedDisks = false;
  };

  ha = cluster {
    inherit pkgs;
    name = "ha";
    configDir = ../clusters/ha;
    testScript = builtins.readFile ./ha.py;
    # S3 for backups (§7), at 192.168.1.4: versitygw over a directory, where
    # each bucket is a directory and each object a file.
    extraNodes.s3 =
      { pkgs, ... }:
      {
        networking.firewall.allowedTCPPorts = [ 9000 ];
        # Drives the rolling reboot, since every cluster node goes down in it.
        environment.systemPackages = [ (pkgs.callPackage ../package.nix { }) ];
        environment.etc."anastro-repo".source = ../clusters/ha;
        systemd.tmpfiles.rules = [ "d /var/lib/s3/anastro-backups 0755 root root -" ];
        systemd.services.versitygw = {
          wantedBy = [ "multi-user.target" ];
          environment = {
            ROOT_ACCESS_KEY_ID = "anastro";
            ROOT_SECRET_ACCESS_KEY = "insecure-backups";
            VGW_PORT = ":9000";
          };
          serviceConfig.ExecStart = "${pkgs.versitygw}/bin/versitygw posix /var/lib/s3";
        };
      };
  };
}
