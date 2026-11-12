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
    installer = true;
    # An OpenTelemetry Collector at 192.168.1.2 for the node's OTLP export
    # (§10), writing what it gets to files, with the authorization header the
    # node sends as a resource attribute.
    extraNodes.otel = {
      networking.firewall.allowedTCPPorts = [ 4318 ];
      services.opentelemetry-collector = {
        enable = true;
        settings = {
          receivers.otlp.protocols.http = {
            endpoint = "0.0.0.0:4318";
            include_metadata = true;
          };
          processors.resource.attributes = [
            {
              key = "test.authorization";
              from_context = "metadata.authorization";
              action = "upsert";
            }
          ];
          exporters = {
            "file/metrics" = {
              path = "/var/lib/opentelemetry-collector/metrics.json";
              append = true;
            };
            "file/logs" = {
              path = "/var/lib/opentelemetry-collector/logs.json";
              append = true;
            };
          };
          service.pipelines = {
            metrics = {
              receivers = [ "otlp" ];
              processors = [ "resource" ];
              exporters = [ "file/metrics" ];
            };
            logs = {
              receivers = [ "otlp" ];
              processors = [ "resource" ];
              exporters = [ "file/logs" ];
            };
          };
        };
      };
    };
  };

  # The single node installed from the ISO as a CD-ROM (BMC virtual media).
  iso = cluster {
    inherit pkgs;
    name = "iso";
    configDir = ../clusters/single;
    testScript = builtins.readFile ./iso.py;
    seedDisks = false;
    installer = "iso";
  };

  ha = cluster {
    inherit pkgs;
    name = "ha";
    configDir = ../clusters/ha;
    testScript = builtins.readFile ./ha.py;
    # Image versions to upgrade to: 2 of a later epoch, so version 1 can't
    # come back; 3 never gets healthy, so it rolls back.
    releases = {
      "2".anastro.image.epoch = 2;
      "3" = {
        anastro.image.epoch = 2;
        systemd.services.anastro-healthy.script = pkgs.lib.mkForce "exit 1";
      };
    };
    # S3 for backups (§7), at 192.168.1.4: versitygw over a directory, where
    # each bucket is a directory and each object a file.
    extraNodes.s3 =
      { pkgs, ... }:
      {
        # S3 on 9000; releases to upgrade to on 8082 and 8083.
        networking.firewall.allowedTCPPorts = [
          9000
          8082
          8083
        ];
        # Drives the rolling reboot, since every cluster node goes down in it.
        environment.systemPackages = [
          (pkgs.callPackage ../package.nix { }).ctl
          pkgs.python3
        ];
        environment.etc."anastro-repo".source = ../clusters/ha;
        # The operator brings the cluster back from here once every node is lost.
        environment.etc."anastro-dev/age.key".source = ../dev/age.key;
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
