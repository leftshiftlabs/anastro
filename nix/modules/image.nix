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
  };

  config = {
    system.image = {
      id = "anastro";
      inherit (cfg) version;
    };

    image.repart = {
      enable = true;
      name = "anastro";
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
            SizeMinBytes = "256M";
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
    systemd.repart.partitions."30-var" = {
      Type = "var";
      Format = "ext4";
      Label = "var";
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
    };

    boot.loader.grub.enable = false;
    # Nothing builds or installs on a node: the store is read-only.
    nix.enable = false;
  };
}
