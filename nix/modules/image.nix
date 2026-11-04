# The node image as a disk (§3.1): an ESP with systemd-boot and a UKI, and the
# Nix store as a read-only erofs partition labeled with the image's version,
# which that version's UKI mounts. The root filesystem is a tmpfs; /var (STATE)
# is a partition systemd-repart creates on first boot from the disk's free
# space.
#
# TODO: dm-verity on the store partition (nixpkgs' verityStore). On this
# nixpkgs, /dev/mapper/usr never appears in the initrd, in its own
# appliance-repart-image-verity-store test too.
{
  config,
  lib,
  pkgs,
  modulesPath,
  ...
}:

let
  cfg = config.anastro.image;
  efiArch = pkgs.stdenv.hostPlatform.efiArch;
  inherit (config.system.boot.loader) ukiFile;
  storeLabel = "anastro_${cfg.version}";
in
{
  imports = [ "${modulesPath}/image/repart.nix" ];

  options.anastro.image = {
    version = lib.mkOption {
      type = lib.types.str;
      default = "1";
      description = "The image's version: in os-release, the UKI's name and the store partition's label.";
    };

    disk = lib.mkOption {
      type = lib.types.str;
      default = "/dev/vda";
      description = "The disk the image boots from, where first boot adds /var.";
    };

    slotSize = lib.mkOption {
      type = lib.types.str;
      default = "3G";
      description = "Size of each store slot (A and B): room for the largest release.";
    };
  };

  config = {
    system.image = {
      id = "anastro";
      inherit (cfg) version;
    };

    image.repart = {
      enable = true;
      name = "anastro";
      # anastro_<version>.store.raw: the store slot's contents, for upgrades.
      split = true;
      partitions = {
        "00-esp" = {
          contents = {
            "/EFI/Linux/${ukiFile}".source = "${config.system.build.uki}/${ukiFile}";
            "/EFI/BOOT/BOOT${lib.toUpper efiArch}.EFI".source =
              "${pkgs.systemd}/lib/systemd/boot/efi/systemd-boot${efiArch}.efi";
            "/loader/loader.conf".source = pkgs.writeText "loader.conf" ''
              timeout 0
              editor no
            '';
          };
          repartConfig = {
            Type = "esp";
            Format = "vfat";
            Label = "ESP";
            SizeMinBytes = "512M";
          };
        };
        "20-store" = {
          storePaths = [ config.system.build.toplevel ];
          nixStorePrefix = "/";
          repartConfig = {
            Type = "usr";
            Format = "erofs";
            Label = storeLabel;
            Minimize = "best";
            SplitName = "store";
          };
        };
      };
    };

    # The first boot gives the rest of the disk to /var.
    boot.initrd.systemd = {
      repart = {
        enable = true;
        device = cfg.disk;
      };
      extraBin."mkfs.ext4" = "${pkgs.e2fsprogs}/bin/mkfs.ext4";

      # The root is a tmpfs, so keep the machine ID on /var: otherwise every
      # boot is a first boot, and systemd-creds won't keep its host key there.
      services.anastro-machine-id = {
        description = "Machine ID from /var";
        wantedBy = [ "initrd.target" ];
        after = [ "sysroot-var.mount" ];
        requires = [ "sysroot-var.mount" ];
        before = [ "initrd-switch-root.target" ];
        unitConfig.DefaultDependencies = false;
        serviceConfig.Type = "oneshot";
        script = ''
          id=/sysroot/var/lib/machine-id
          if [ ! -s "$id" ]; then
            mkdir -p /sysroot/var/lib
            tr -d - </proc/sys/kernel/random/uuid >"$id"
          fi
          mkdir -p /sysroot/etc
          cp "$id" /sysroot/etc/machine-id
        '';
      };
    };
    # Slot A is the image's store partition, grown to the slot size; slot B
    # starts empty, for the first upgrade to fill (systemd-sysupdate).
    systemd.repart.partitions = {
      "00-esp".Type = "esp";
      "20-store-a" = {
        Type = "usr";
        SizeMinBytes = cfg.slotSize;
        SizeMaxBytes = cfg.slotSize;
      };
      "21-store-b" = {
        Type = "usr";
        Label = "_empty";
        SizeMinBytes = cfg.slotSize;
        SizeMaxBytes = cfg.slotSize;
      };
      "30-var" = {
        Type = "var";
        Format = "ext4";
        Label = "var";
      };
    };

    fileSystems = {
      "/" = {
        fsType = "tmpfs";
        options = [ "mode=0755" ];
      };
      "/nix/store" = {
        device = "/dev/disk/by-partlabel/${storeLabel}";
        fsType = "erofs";
        options = [ "ro" ];
        neededForBoot = true;
      };
      "/var" = {
        device = "/dev/disk/by-partlabel/var";
        fsType = "ext4";
        neededForBoot = true;
      };
      # For systemd-sysupdate's new UKIs and systemd-bless-boot.
      "/efi" = {
        device = "/dev/disk/by-partlabel/ESP";
        fsType = "vfat";
        options = [
          "umask=0077"
          "x-systemd.automount"
          "noauto"
        ];
      };
    };

    # A release: the UKI and the store slot's contents, as systemd-sysupdate
    # fetches them (POST /v1/upgrade).
    system.build.release = pkgs.runCommand "anastro-release-${cfg.version}" { } ''
      mkdir $out
      cp ${config.system.build.uki}/${ukiFile} $out/
      cp ${config.system.build.image}/anastro_${cfg.version}.store.raw $out/
      (cd $out && sha256sum * > SHA256SUMS)
    '';

    # A new version boots with three tries (systemd-boot counts them down). It
    # is blessed once machined reports the node healthy; until then the boot
    # isn't complete, and a node that doesn't get healthy reboots, until
    # systemd-boot falls back to the version before.
    systemd.services.anastro-healthy = {
      description = "Wait for the node to be healthy before blessing this boot";
      requiredBy = [ "boot-complete.target" ];
      before = [ "boot-complete.target" ];
      after = [ "anastro-machined.service" ];
      unitConfig = {
        # Only on a boot being counted: a blessed version never reboots itself.
        ConditionPathExists = "/sys/firmware/efi/efivars/LoaderBootCountPath-4a67b082-0a4c-41cf-b6c7-440b29bb8c4f";
        FailureAction = "reboot";
      };
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
      };
      script = ''
        for _ in $(seq 1 300); do
          [ -e /run/anastro/healthy ] && exit 0
          sleep 1
        done
        echo "the node didn't get healthy in 5 minutes" >&2
        exit 1
      '';
    };

    boot.loader.grub.enable = false;
    # Nothing builds or installs on a node: the store is read-only.
    nix.enable = false;
  };
}
