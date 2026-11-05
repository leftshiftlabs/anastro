# The node image as a disk (§3.1): an ESP with systemd-boot and a UKI, and the
# Nix store as a read-only erofs partition labeled with the image's version,
# which that version's UKI mounts. The root filesystem is a tmpfs; /var (STATE)
# is a partition systemd-repart creates on first boot from the disk's free
# space.
#
# The installer (system.build.installer) boots the same system from its own
# disk (a USB stick, say) with nothing kept: /var is a tmpfs. In maintenance
# mode, the first config makes machined write this image to the config's
# node.install_disk (§3.4): the ESP, slot A (from the installer's store, which
# holds the installed system's closure too), an empty slot B and /var with the
# node's key and config, so the installed node keeps the identity the operator
# saw.
#
# TODO: dm-verity on the store partition (nixpkgs' verityStore). On this
# nixpkgs, /dev/mapper/usr never appears in the initrd, in its own
# appliance-repart-image-verity-store test too.
{
  config,
  lib,
  pkgs,
  modulesPath,
  utils,
  extendModules,
  ...
}:

let
  cfg = config.anastro.image;
  efiArch = pkgs.stdenv.hostPlatform.efiArch;
  inherit (config.system.boot.loader) ukiFile;
  storeLabel = if cfg.installer then "anastro-installer_${cfg.version}" else "anastro_${cfg.version}";
  storeDevice = "/dev/disk/by-partlabel/${storeLabel}";

  loaderConf = pkgs.writeText "loader.conf" ''
    timeout 0
    editor no
  '';
  systemdBoot = "${pkgs.systemd}/lib/systemd/boot/efi/systemd-boot${efiArch}.efi";
  esp = pkgs.runCommand "anastro-esp-${cfg.version}" { } ''
    mkdir -p $out/EFI/Linux $out/EFI/BOOT $out/loader
    cp ${config.system.build.uki}/${ukiFile} $out/EFI/Linux/
    cp ${systemdBoot} $out/EFI/BOOT/BOOT${lib.toUpper efiArch}.EFI
    cp ${loaderConf} $out/loader/loader.conf
  '';

  # What the installer writes to node.install_disk: systemd-repart definitions
  # for this image, as first boot would leave it.
  payload = pkgs.runCommand "anastro-install-${cfg.version}" { } ''
    mkdir -p $out/repart.d
    cat > $out/repart.d/00-esp.conf <<EOF
    [Partition]
    Type=esp
    Format=vfat
    Label=ESP
    SizeMinBytes=512M
    SizeMaxBytes=512M
    CopyFiles=${esp}:/
    EOF
    # Slot A starts empty: machined fills it from the installer's own store,
    # which holds this system's closure (store-paths), rather than the
    # installer carrying a second copy as an image.
    cat > $out/repart.d/20-store-a.conf <<EOF
    [Partition]
    Type=usr
    Label=anastro_${cfg.version}
    SizeMinBytes=${cfg.slotSize}
    SizeMaxBytes=${cfg.slotSize}
    EOF
    cp ${pkgs.closureInfo { rootPaths = [ config.system.build.toplevel ]; }}/store-paths $out/store-paths
    cat > $out/repart.d/21-store-b.conf <<EOF
    [Partition]
    Type=usr
    Label=_empty
    SizeMinBytes=${cfg.slotSize}
    SizeMaxBytes=${cfg.slotSize}
    EOF
    cat > $out/repart.d/30-var.conf <<EOF
    [Partition]
    Type=var
    Format=ext4
    Label=var
    CopyFiles=/var/lib/anastro-node:/lib/anastro-node
    EOF
  '';

  installerSystem = extendModules {
    modules = [
      {
        anastro.image.installer = true;
        systemd.services.anastro-machined = {
          environment.ANASTRO_INSTALL = "${payload}";
          path = [
            pkgs.e2fsprogs
            pkgs.dosfstools
            pkgs.mtools
            pkgs.erofs-utils
            pkgs.gnutar
          ];
        };
      }
    ];
  };
in
{
  imports = [
    "${modulesPath}/image/repart.nix"
    ./slim.nix
  ];

  options.anastro.image = {
    version = lib.mkOption {
      type = lib.types.str;
      default = "1";
      description = "The image's version: in os-release, the UKI's name and the store partition's label.";
    };

    installer = lib.mkOption {
      type = lib.types.bool;
      default = false;
      internal = true;
      description = "This is the installer's system (system.build.installer).";
    };

    slotSize = lib.mkOption {
      type = lib.types.str;
      default = "3G";
      description = "Size of each store slot (A and B): room for the largest release.";
    };
  };

  config = lib.mkMerge [
    {
      system.image = {
        id = "anastro";
        inherit (cfg) version;
      };

      image.repart = {
        enable = true;
        name = if cfg.installer then "anastro-installer" else "anastro";
        # anastro_<version>.store.raw: the store slot's contents, for upgrades
        # and the installer.
        split = !cfg.installer;
        partitions = {
          "00-esp" = {
            contents = {
              "/EFI/Linux/${ukiFile}".source = "${config.system.build.uki}/${ukiFile}";
              "/EFI/BOOT/BOOT${lib.toUpper efiArch}.EFI".source = systemdBoot;
              "/loader/loader.conf".source = loaderConf;
            };
            repartConfig = {
              Type = "esp";
              Format = "vfat";
              # Not "ESP": an installed node mounts its own by that label.
              Label = if cfg.installer then "installer" else "ESP";
            }
            # The installer's only holds what it boots; the installed one, UKIs
            # for two versions.
            // {
              SizeMinBytes = if cfg.installer then "256M" else "512M";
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
              Compression = "zstd";
              CompressionLevel = "19";
            }
            // lib.optionalAttrs (!cfg.installer) { SplitName = "store"; };
          };
        };
      };

      fileSystems = {
        "/" = {
          fsType = "tmpfs";
          options = [ "mode=0755" ];
        };
        "/nix/store" = {
          device = storeDevice;
          fsType = "erofs";
          options = [ "ro" ];
          neededForBoot = true;
        };
      };

      boot.loader.grub.enable = false;
      # Nothing builds or installs on a node: the store is read-only.
      nix.enable = false;
    }

    (lib.mkIf cfg.installer {
      # Nothing kept: every boot of the installer is a new node in maintenance
      # mode, until it installs itself.
      fileSystems."/var" = {
        fsType = "tmpfs";
        options = [ "mode=0755" ];
        neededForBoot = true;
      };
    })

    (lib.mkIf (!cfg.installer) {
      # The installer, as a disk image to write to a USB stick.
      system.build.installer =
        let
          inst = installerSystem.config;
        in
        pkgs.runCommand "anastro-installer-${cfg.version}" { nativeBuildInputs = [ pkgs.mtools ]; } ''
          # Once, systemd-repart left the UKI off a full-enough ESP without an
          # error: check it's there.
          mdir -i ${inst.system.build.image}/${inst.image.filePath}@@1M ::/EFI/Linux/${ukiFile}
          mkdir $out
          ln -s ${inst.system.build.image}/${inst.image.filePath} $out/anastro-installer.raw
        '';

      # The first boot gives the rest of the disk to /var, on the disk this
      # version's store is on: whichever the node booted from.
      boot.initrd.systemd = {
        repart = {
          enable = true;
          device = "/run/anastro-disk";
        };
        services.systemd-repart = {
          requires = lib.mkForce [ "anastro-disk.service" ];
          after = lib.mkForce [ "anastro-disk.service" ];
        };
        services.anastro-disk =
          let
            device = "${utils.escapeSystemdPath storeDevice}.device";
          in
          {
            description = "Find the disk the node booted from";
            requires = [ device ];
            after = [ device ];
            unitConfig.DefaultDependencies = false;
            serviceConfig = {
              Type = "oneshot";
              RemainAfterExit = true;
            };
            script = ''
              part=$(readlink -f ${storeDevice})
              disk=$(readlink -f "/sys/class/block/''${part##*/}")
              disk=''${disk%/*}
              ln -sfn "/dev/''${disk##*/}" /run/anastro-disk
            '';
          };
        extraBin."mkfs.ext4" = "${pkgs.e2fsprogs}/bin/mkfs.ext4";

        # The root is a tmpfs, so keep the machine ID on /var: otherwise every
        # boot is a first boot, and systemd-creds won't keep its host key there.
        services.anastro-machine-id = {
          description = "Machine ID from /var";
          wantedBy = [ "initrd.target" ];
          # /etc is an overlay (perlless): write into it, not under it.
          after = [
            "sysroot-var.mount"
            "sysroot-etc.mount"
          ];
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
    })
  ];
}
