# The node image as a disk (§3.1): an ESP with systemd-boot and a UKI, and the
# Nix store as a read-only erofs partition checked by dm-verity: a hash
# partition beside it holds the hash tree, whose root hash the UKI carries
# (usrhash=). systemd mounts the store at /usr and /nix/store binds
# /usr/nix/store. The root filesystem is a tmpfs; /var (STATE) is a partition
# systemd-repart creates on first boot from the disk's free space, LUKS2 with
# its key sealed by the TPM to the Secure Boot state (PCR 7) and to PCR 11 as
# measured by a UKI the image's PCR key signed. Production evaluation refuses
# to build without the public Secure Boot and PCR policy material.
#
# The installer (system.build.installer) is the same store and hash
# partitions with another ESP: a UKI that boots them with nothing kept (/var on
# the root's tmpfs) and machined in install mode. In maintenance mode, the
# first config makes machined write the image to the config's
# node.install_disk (§3.4): the ESP, slot A (the installer's own store and hash
# partitions, block for block), an empty slot B and /var with the node's key
# and config, so the installed node keeps the identity the operator saw.
#
# The installer ISO (system.build.iso) is for servers installed over BMC
# virtual media, a CD-ROM whose partitions Linux doesn't see: its store and
# hash tree are files on the ISO9660 filesystem, which the initrd attaches as
# loop devices for dm-verity to check, and its ESP is El Torito's boot image
# (and a GPT partition, so it boots from a USB stick too).
#
# With anastro.image.secureBoot.publicKeys, the reproducible image carries the
# public enrollment material and an unsigned PCR policy. The private db and PCR
# keys are supplied only to system.build.secureBootSign at runtime; that local
# command signs copies outside the Nix store. The installed UKI (not the
# installer's) carries its PCR 11 values signed once for each epoch up to the
# image's, so a UKI of an earlier epoch can't open /var.
{
  config,
  lib,
  pkgs,
  modulesPath,
  ...
}:

let
  cfg = config.anastro.image;
  anastrod = lib.getExe' config.services.anastro.package "anastrod";
  nodeStateDir = "/var/lib/anastro-node";
  efiArch = pkgs.stdenv.hostPlatform.efiArch;
  inherit (config.system.boot.loader) ukiFile;
  installerUkiFile = "anastro-installer_${cfg.version}.efi";
  verityLabel = "anastro_${cfg.version}_verity";
  # The hash tree for a full slot, with room to spare.
  veritySize = "64M";

  legacyKeys = cfg.secureBoot.keys;
  suppliedPublicKeys = cfg.secureBoot.publicKeys;
  production = !cfg.development;
  legacyKeysMessage = "anastro.image.secureBoot.keys is unsafe and has been removed; rotate keys previously passed through it, set secureBoot.publicKeys to the new public directory, and use system.build.secureBootSign with the private directory at runtime";
  # Assertions protect normal NixOS evaluation. These throws also protect
  # callers that evaluate system.build.image or another output directly.
  publicKeys =
    if legacyKeys != null then
      throw legacyKeysMessage
    else if production && suppliedPublicKeys == null then
      throw "production images require anastro.image.secureBoot.publicKeys; set anastro.image.development = true only for a local development or test image"
    else if suppliedPublicKeys != null then
      import ../secureboot-public.nix {
        inherit lib pkgs;
        source = suppliedPublicKeys;
      }
    else
      null;
  secureBootEnabled = publicKeys != null;

  # /var's TPM policy: PCR 7, and PCR 11 as any UKI measures it whose PCR 11
  # values the PCR key signed for this epoch (policy reference
  # anastro-epoch-<n>). Only the public key enters the image's store closure.
  pcrPublicKey = "${publicKeys}/tpm2-pcr-public-key.pem";
  policyref = epoch: "anastro-epoch-${toString epoch}";
  tpm2Args = [
    "--tpm2-pcrs=7"
  ]
  ++ lib.optionals secureBootEnabled [
    "--tpm2-public-key=${pcrPublicKey}"
    "--tpm2-public-key-pcrs=11"
    "--tpm2-public-key-policyref=${policyref cfg.epoch}"
  ];
  # Ask ukify for the unsigned policy digests. The local signer fills their
  # signatures and joins the .pcrsig section before applying the db signature.
  # ukify 262 accepts policy references only with private signing keys and
  # drops them in policy-digest mode. Supply them to systemd-measure instead.
  offlineMeasure = pkgs.buildPackages.writeShellScriptBin "systemd-measure" ''
    exec ${pkgs.buildPackages.python3}/bin/python3 ${../pcr-policy-digest.py} \
      ${pkgs.buildPackages.systemd}/lib/systemd/systemd-measure \
      ${lib.escapeShellArg (builtins.toJSON (map policyref (lib.range 1 cfg.epoch)))} "$@"
  '';
  pcrPolicy = toString ([
    "--pcr-banks=sha256"
    "--pcrpkey=${pcrPublicKey}"
    "--pcr-public-key=${pcrPublicKey}"
    "--policy-digest"
    "--json=short"
    "--tools=${offlineMeasure}/bin"
  ]);

  loaderConf = pkgs.writeText "loader.conf" (
    ''
      timeout 0
      editor no
    ''
    + lib.optionalString secureBootEnabled ''
      secure-boot-enroll ${cfg.secureBoot.enroll}
    ''
  );
  systemdBoot = "${pkgs.systemd}/lib/systemd/boot/efi/systemd-boot${efiArch}.efi";
  bootEfi = "/EFI/BOOT/BOOT${lib.toUpper efiArch}.EFI";
  # An ESP's files: systemd-boot, its settings and the Secure Boot keys it
  # enrolls, under `prefix`.
  espFiles =
    prefix:
    {
      "${prefix}${bootEfi}".source = systemdBoot;
      "${prefix}/loader/loader.conf".source = loaderConf;
    }
    // lib.optionalAttrs secureBootEnabled (
      lib.genAttrs' [ "PK" "KEK" "db" ] (
        k: lib.nameValuePair "${prefix}/loader/keys/auto/${k}.auth" { source = "${publicKeys}/${k}.auth"; }
      )
    );

  # The store and hash partitions' UUIDs, and the root hash, from the image
  # before its ESP (the UKI needs the root hash, and the ESP the UKI).
  # systemd finds the partitions by these UUIDs: the root hash's halves.
  repartOutput = "${config.system.build.intermediateImage}/repart-output.json";
  verityVars = ''
    usrhash=$(jq -r '.[] | select(.type | startswith("usr-") and endswith("-verity")) | .roothash' ${repartOutput})
    datauuid=$(jq -r '.[] | select(.type | startswith("usr-") and (endswith("-verity") | not)) | .uuid' ${repartOutput})
    hashuuid=$(jq -r '.[] | select(.type | startswith("usr-") and endswith("-verity")) | .uuid' ${repartOutput})
    # The installer's copies have UUIDs of their own, so an installed node
    # never mounts its store from an installer left plugged in.
    installer_uuid() {
      h=$(printf 'anastro-installer:%s' "$1" | sha256sum | cut -c1-32)
      echo "''${h:0:8}-''${h:8:4}-''${h:12:4}-''${h:16:4}-''${h:20:12}"
    }
    # The ISO's volume ID, which its UKI finds it by: of this store alone.
    isolabel=ANASTRO_$(echo "''${usrhash:0:16}" | tr a-f A-F)
  '';

  # What the installer writes to node.install_disk: systemd-repart definitions
  # for this image, as first boot would leave it. machined adds where the ESP's
  # files and slot A's blocks come from (the installer's), and slot A's UUIDs.
  payload = pkgs.runCommand "anastro-install-${cfg.version}" { } ''
    mkdir -p $out/repart.d
    cat > $out/repart.d/00-esp.conf <<EOF
    [Partition]
    Type=esp
    Format=vfat
    Label=ESP
    SizeMinBytes=512M
    SizeMaxBytes=512M
    EOF
    cat > $out/repart.d/10-store-verity-a.conf <<EOF
    [Partition]
    Type=usr-verity
    Label=${verityLabel}
    SizeMinBytes=${veritySize}
    SizeMaxBytes=${veritySize}
    EOF
    cat > $out/repart.d/20-store-a.conf <<EOF
    [Partition]
    Type=usr
    Label=anastro_${cfg.version}
    SizeMinBytes=${cfg.slotSize}
    SizeMaxBytes=${cfg.slotSize}
    EOF
    cat > $out/repart.d/21-store-verity-b.conf <<EOF
    [Partition]
    Type=usr-verity
    Label=_empty
    SizeMinBytes=${veritySize}
    SizeMaxBytes=${veritySize}
    EOF
    cat > $out/repart.d/22-store-b.conf <<EOF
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
    Encrypt=tpm2
    CopyFiles=/var/lib/anastro-node:/lib/anastro-node
    EOF
    # How /var's key is sealed: systemd-repart's options.
    printf '%s\n' ${lib.escapeShellArgs tpm2Args} > $out/tpm2-args
  '';

  # A UKI for this store: its root hash on the command line, and `extra`;
  # with `pcr`, its PCR 11 values signed.
  mkUki =
    file: extra: pcr:
    pkgs.runCommand file
      {
        nativeBuildInputs = [
          pkgs.buildPackages.jq
          pkgs.buildPackages.systemdUkify
        ];
      }
      ''
        ${verityVars}
        mkdir $out
        ukify build \
          --config=${config.boot.uki.configFile} \
          --cmdline="init=${config.system.build.toplevel}/init ${toString config.boot.kernelParams} usrhash=$usrhash ${extra}" \
          ${lib.optionalString (pcr && secureBootEnabled) pcrPolicy} \
          --output=$out/${file} ${lib.optionalString (pcr && secureBootEnabled) "> $out/${file}.pcrs"}
      '';

  # The installer's UKI: the same system, from the installer's own copies of
  # the store and hash partitions, with machined in install mode. Its PCR 11
  # values aren't signed: signed with the same db key, it would otherwise open
  # an installed node's /var.
  installerUki =
    mkUki installerUkiFile
      "systemd.verity_usr_data=PARTUUID=$(installer_uuid $datauuid) systemd.verity_usr_hash=PARTUUID=$(installer_uuid $hashuuid) anastro.installer systemd.setenv=ANASTRO_INSTALL=${payload}"
      false;

  # The installer's ESP: what it boots, and under /anastro the installed
  # node's ESP (systemd-boot only looks in /EFI/Linux).
  installerImage = config.system.build.image.overrideAttrs (
    _: prev: {
      pname = "anastro-installer";
      finalPartitions = prev.finalPartitions // {
        "00-esp" = prev.finalPartitions."00-esp" // {
          contents =
            espFiles ""
            // espFiles "/anastro"
            // {
              "/EFI/Linux/${installerUkiFile}".source = "${installerUki}/${installerUkiFile}";
              "/anastro/EFI/Linux/${ukiFile}".source = "${config.system.build.uki}/${ukiFile}";
            };
        };
      };
      nativeBuildInputs = prev.nativeBuildInputs ++ [ pkgs.buildPackages.jq ];
      postBuild = ''
        ${verityVars}
        # Not "ESP": an installed node mounts its own by that label.
        sfdisk --part-label ${config.image.baseName}.raw 1 installer
        sfdisk --part-uuid ${config.image.baseName}.raw 2 "$(installer_uuid $hashuuid)"
        sfdisk --part-uuid ${config.image.baseName}.raw 3 "$(installer_uuid $datauuid)"
        sfdisk --part-label ${config.image.baseName}.raw 2 installer_${cfg.version}_verity
        sfdisk --part-label ${config.image.baseName}.raw 3 installer_${cfg.version}
      '';
    }
  );

  # The ISO's filesystem, where the initrd mounts it (machined installs the
  # ESP's files from it), and the loop devices it attaches its store and hash
  # tree as, which dm-verity opens and machined copies slot A from.
  isoMount = "/run/anastro-iso";
  isoStore = "/dev/disk/anastro-installer/store";
  isoVerity = "/dev/disk/anastro-installer/verity";
  isoRules = ''
    SUBSYSTEM=="block", KERNEL=="loop[0-9]*", ENV{ID_LOOP_BACKING_FILENAME}=="${isoMount}/store/store.raw", SYMLINK+="${lib.removePrefix "/dev/" isoStore}"
    SUBSYSTEM=="block", KERNEL=="loop[0-9]*", ENV{ID_LOOP_BACKING_FILENAME}=="${isoMount}/store/verity.raw", SYMLINK+="${lib.removePrefix "/dev/" isoVerity}"
  '';

  # The ISO's UKI: the installer's, its store from the ISO with this volume ID
  # (anastro.iso=) rather than from partitions.
  isoUki =
    mkUki installerUkiFile
      "systemd.verity_usr_data=${isoStore} systemd.verity_usr_hash=${isoVerity} anastro.installer anastro.iso=$isolabel systemd.setenv=ANASTRO_INSTALL=${payload}"
      false;

  # Shell that puts espFiles-style `files` under `dir`.
  installFiles =
    dir: files:
    lib.concatStrings (
      lib.mapAttrsToList (path: f: "install -D -m 0644 ${f.source} ${dir}${path}\n") files
    );
in
{
  imports = [
    "${modulesPath}/image/repart.nix"
    ./slim.nix
  ];

  options.anastro.image = {
    development = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = ''
        Build an unsigned local development or test image. Such images have a
        release refusal marker, use PCR 7 without a signed PCR 11 policy, and
        cannot be signed by anastroctl or accepted by a production node.
      '';
    };

    version = lib.mkOption {
      type = lib.types.str;
      default = "1";
      description = "The image's version: in os-release, the UKI's name and the store partitions' labels.";
    };

    slotSize = lib.mkOption {
      type = lib.types.str;
      default = "3G";
      description = "Size of each store slot (A and B): room for the largest release.";
    };

    epoch = lib.mkOption {
      type = lib.types.ints.positive;
      default = 1;
      description = ''
        The image's epoch, raised by a release that older ones mustn't come
        back after (a security fix). Once a node has booted a release of this
        epoch and found it healthy, /var's key is sealed again so that only a
        UKI signed for this epoch or a later one opens it: an earlier release
        no longer boots there. Release generation orders releases within an
        epoch.
      '';
    };

    generation = lib.mkOption {
      type = lib.types.addCheck lib.types.ints.positive (value: value <= 9223372036854775807);
      description = ''
        The monotonically increasing release generation within this epoch.
        Never reuse a generation for different artifacts. A higher epoch may
        restart at generation 1.
      '';
    };

    # Kept only to turn the old, dangerous interface into a direct migration
    # error. `raw` avoids coercing a supplied path and copying it to the store.
    secureBoot.keys = lib.mkOption {
      type = lib.types.raw;
      default = null;
      description = ''
        Removed because a Nix path copies private keys into the store. Use
        secureBoot.publicKeys and sign the unsigned output with
        system.build.secureBootSign.
      '';
    };

    secureBoot.publicKeys = lib.mkOption {
      # raw keeps strings from being coerced to mutable filesystem paths. The
      # sanitizer accepts only a literal Nix path and snapshots each file.
      type = lib.types.raw;
      default = null;
      description = ''
        A directory containing only PK.auth, KEK.auth, db.auth, db.crt and
        tpm2-pcr-public-key.pem. Nix builds reproducible unsigned artifacts
        from these public files. Run system.build.secureBootSign locally with
        the separate private directory to produce deployable signed copies.
      '';
    };

    secureBoot.enroll = lib.mkOption {
      type = lib.types.enum [
        "off"
        "manual"
        "if-safe"
        "force"
      ];
      default = "if-safe";
      description = ''
        When systemd-boot enrolls the keys, the firmware being in setup mode
        (loader.conf's secure-boot-enroll): if-safe, on its own only where it
        knows it runs in a VM, and from its menu otherwise; force, on its own
        always.
      '';
    };
  };

  config = {
    assertions = [
      {
        assertion = legacyKeys == null;
        message = legacyKeysMessage;
      }
      {
        assertion = !production || suppliedPublicKeys != null;
        message = "production images require anastro.image.secureBoot.publicKeys; set anastro.image.development = true only for a local development or test image";
      }
      {
        assertion = production || suppliedPublicKeys == null;
        message = "development images must not use production Secure Boot material; remove secureBoot.publicKeys or disable anastro.image.development";
      }
    ];

    warnings = lib.optional cfg.development ''
      ANASTRO DEVELOPMENT IMAGE: Secure Boot and signed PCR 11 policy binding
      are disabled. This image and its release output are not publishable.
    '';

    system.image = {
      id = "anastro";
      inherit (cfg) version;
    };

    # These exact fields are part of the release admission ABI. ukify copies
    # /etc/os-release into the measured `.osrel` section, Authenticode covers
    # it, and both operator signing and node admission require this tuple to
    # match ANASTRO-SECURITY.json and the release filenames.
    system.nixos.extraOSReleaseArgs = {
      ANASTRO_RELEASE_VERSION = cfg.version;
      ANASTRO_RELEASE_EPOCH = toString cfg.epoch;
      ANASTRO_RELEASE_GENERATION = toString cfg.generation;
    };

    image.repart = {
      enable = true;
      name = "anastro";
      # anastro_<version>.{store,verity}.raw: the store slot's contents, for
      # upgrades.
      split = true;
      verityStore = {
        enable = true;
        ukiPath = "/EFI/Linux/${ukiFile}";
      };
      partitions = {
        "00-esp" = {
          contents = espFiles "";
          repartConfig = {
            Type = "esp";
            Format = "vfat";
            Label = "ESP";
            # UKIs for two versions, or the installer's two.
            SizeMinBytes = "512M";
            SizeMaxBytes = "512M";
          };
        };
        # Fixed size: a later version's hash tree goes in the same slot.
        "10-store-verity".repartConfig = {
          Label = verityLabel;
          Minimize = "off";
          SizeMinBytes = veritySize;
          SizeMaxBytes = veritySize;
          # The sector size otherwise: 512 bytes, eight times the hashing.
          VerityDataBlockSizeBytes = 4096;
          VerityHashBlockSizeBytes = 4096;
          SplitName = "verity";
        };
        # Last, so the first boot can grow it to the slot's size.
        "20-store" = {
          # The installer's payload is in the store its UKI boots.
          storePaths = [ payload ];
          # /usr is the store partition: /usr/bin/env too.
          contents."/bin/env".source = "${pkgs.coreutils}/bin/env";
          repartConfig = {
            Label = "anastro_${cfg.version}";
            Minimize = "best";
            Compression = "zstd";
            CompressionLevel = "19";
            # Without it, systemd-repart (261.3 and later) makes 512-byte
            # erofs blocks for a 512-byte-sector image, whose checksum
            # libblkid (2.42) can't check: udev then finds no filesystem on
            # /dev/mapper/usr and systemd never sees it.
            FileSystemSectorSize = 4096;
            SplitName = "store";
          };
        };
      };
    };
    environment.usrbinenv = null;
    # The root hash's reproducible UKI. The local signer adds PCR and db
    # signatures to a copy when Secure Boot is configured.
    system.build.uki = lib.mkForce (mkUki ukiFile "" true);

    # Public metadata used by the local signer. The private paths are runtime
    # arguments to that command and are absent from every derivation here.
    system.build.secureBootMetadata = lib.mkIf secureBootEnabled (
      pkgs.runCommand "anastro-secureboot-metadata-${cfg.version}" { nativeBuildInputs = [ pkgs.jq ]; } ''
        ${verityVars}
        mkdir $out
        printf '%s\n' "$isolabel" >$out/iso-label
        printf '%s\n' "anastro_${cfg.version}_$datauuid.store.raw" >$out/release-store-file
        printf '%s\n' "anastro_${cfg.version}_$hashuuid.verity.raw" >$out/release-verity-file
      ''
    );
    system.build.secureBootSign = lib.mkIf secureBootEnabled (
      pkgs.callPackage ../secureboot-sign.nix {
        inherit
          bootEfi
          installerUki
          installerUkiFile
          isoUki
          publicKeys
          systemdBoot
          ukiFile
          ;
        imageFile = config.image.filePath;
        isoLabel = "${config.system.build.secureBootMetadata}/iso-label";
        releaseMetadata = config.system.build.secureBootMetadata;
        releaseStoreLimit = cfg.slotSize;
        uki = config.system.build.uki;
        architecture = if pkgs.stdenv.hostPlatform.isAarch64 then "aarch64" else "x86_64";
        version = cfg.version;
      }
    );

    # Deliberately named aliases for the weaker path. The ordinary derivations
    # remain implementation inputs to NixOS and the external signer, but every
    # unsigned release carries a marker that release tooling refuses.
    system.build.developmentImage = lib.mkIf cfg.development config.system.build.image;
    system.build.developmentInstaller = lib.mkIf cfg.development config.system.build.installer;
    system.build.developmentIso = lib.mkIf cfg.development config.system.build.iso;
    system.build.developmentRelease = lib.mkIf cfg.development config.system.build.release;

    fileSystems."/" = {
      fsType = "tmpfs";
      options = [ "mode=0755" ];
    };

    environment.etc."anastro/production-image" = lib.mkIf production {
      text = ''{"format":1,"version":${builtins.toJSON cfg.version},"epoch":${toString cfg.epoch},"generation":${toString cfg.generation}}'';
    };

    systemd.services.anastro-machined.environment = lib.mkIf secureBootEnabled {
      ANASTRO_SECURE_BOOT_CERTIFICATE = "${publicKeys}/db.crt";
      ANASTRO_PCR_PUBLIC_KEY = pcrPublicKey;
    };

    # A production boot is admissible only when firmware enforced Secure Boot,
    # the UKI carries this epoch's signed PCR 11 policy, and /var's only TPM
    # token is bound to PCR 7 plus that policy. PCR7-only nodes must reinstall.
    systemd.services.anastro-image-security = lib.mkIf production {
      description = "Verify the production image boot and /var PCR policy";
      wantedBy = [ "multi-user.target" ];
      before = [ "anastro-machined.service" ];
      after = [
        "local-fs.target"
        "systemd-tmpfiles-setup.service"
      ];
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
      };
      path = [
        pkgs.coreutils
        pkgs.cryptsetup
        pkgs.jq
      ];
      script = ''
        secure_boot=/sys/firmware/efi/efivars/SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c
        [ -r "$secure_boot" ] && [ "$(od -An -tu1 -j4 -N1 "$secure_boot" | tr -d ' ')" = 1 ] || {
          echo "production image booted without Secure Boot" >&2
          exit 1
        }
        ref=$(cryptsetup luksDump --dump-json-metadata /dev/disk/by-partlabel/var | jq -er --argjson epoch ${toString cfg.epoch} '
          [.tokens[] | select(.type == "systemd-tpm2")] as $tokens
          | select(($tokens | length) == 1)
          | $tokens[0]
          | select(
            .["tpm2-pcrs"] == [7]
            and .tpm2_pubkey_pcrs == [11]
            and (.tpm2_pubkey_ref | test("^anastro-epoch-[1-9][0-9]*$")))
          | .tpm2_pubkey_ref as $ref
          | select(($ref | ltrimstr("anastro-epoch-") | tonumber) <= $epoch)
          | $ref
        ') || {
          echo "/var is not bound to PCR 7 and a signed PCR 11 epoch policy accepted by this image; reinstall this PCR7-only or incompletely bound node" >&2
          exit 1
        }
        jq -e --arg ref "$ref" '
          (.sha256 // []) | any(.ref == $ref and (.sig | type == "string") and (.sig | length > 0))
        ' /run/systemd/tpm2-pcr-signature.json >/dev/null || {
          echo "UKI lacks the signed PCR 11 policy for $ref" >&2
          exit 1
        }
        install -d -m 0755 /run/anastro
        touch /run/anastro/image-security-ok
      '';
    };

    boot.loader.grub.enable = false;
    # Nothing builds or installs on a node: the store is read-only.
    nix.enable = false;

    # The installer, as a disk image to write to a USB stick.
    system.build.installer =
      pkgs.runCommand "anastro-installer-${cfg.version}" { nativeBuildInputs = [ pkgs.mtools ]; }
        ''
          # Once, systemd-repart left the UKI off a full-enough ESP without an
          # error: check they're there.
          img=${installerImage}/${config.image.filePath}
          mdir -i $img@@1M ::/EFI/Linux/${installerUkiFile}
          mdir -i $img@@1M ::/anastro/EFI/Linux/${ukiFile}
          mkdir $out
          ln -s $img $out/anastro-installer.raw
        '';

    # The installer as a hybrid ISO, for BMC virtual media (a CD-ROM) or a USB
    # stick. Firmware boots the ESP (systemd-boot and the ISO's UKI): El
    # Torito's boot image, which the GPT also names as an ESP. It's larger
    # than El Torito's load size can say (32 MB), so the load size is 0, which
    # firmware takes as up to the end of the ISO9660 volume (edk2: of its
    # volume space size): the image is a file inside it, not a partition
    # appended after it. The ISO9660 filesystem also holds the installed
    # node's ESP under /anastro, as the installer ESP does, and slot A's store
    # and hash tree (the release's images) under /store.
    system.build.iso =
      pkgs.runCommand "anastro-installer-${cfg.version}-iso"
        {
          nativeBuildInputs = [
            pkgs.buildPackages.jq
            pkgs.buildPackages.dosfstools
            pkgs.buildPackages.mtools
            pkgs.buildPackages.xorriso
          ];
        }
        ''
          ${verityVars}
          ${installFiles "esp" (
            espFiles ""
            // {
              "/EFI/Linux/${installerUkiFile}".source = "${isoUki}/${installerUkiFile}";
            }
          )}
          truncate -s $(( $(du -sk --apparent-size esp | cut -f1) + 16384 ))K esp.img
          mkfs.vfat --invariant -n INSTALLER esp.img
          mcopy -s -i esp.img esp/* ::/
          ${installFiles "iso" (
            espFiles "/anastro"
            // {
              "/anastro/EFI/Linux/${ukiFile}".source = "${config.system.build.uki}/${ukiFile}";
            }
          )}
          release=${config.system.build.release}
          mkdir $out
          xorriso -as mkisofs -o $out/anastro-installer_${cfg.version}.iso \
            -iso-level 3 -rational-rock -volid "$isolabel" \
            -e /esp.img -no-emul-boot -efi-boot-part --efi-boot-image \
            -graft-points iso /esp.img=esp.img \
            /store/store.raw=$release/anastro_${cfg.version}_$datauuid.store.raw \
            /store/verity.raw=$release/anastro_${cfg.version}_$hashuuid.verity.raw
        '';

    # The installer's machined writes the ESP and /var; a full reset
    # destroys /var's key slots (§9.4).
    systemd.services.anastro-machined.path = [
      pkgs.e2fsprogs
      pkgs.dosfstools
      pkgs.mtools
      pkgs.cryptsetup
    ];

    # In maintenance mode machined writes its ticket here (with a QR code)
    # for the gettys to show: the console, all a racked server's operator
    # sees, otherwise ends at a login prompt with no password.
    environment.etc.issue.source = lib.mkForce "/run/anastro/issue";

    boot.initrd.supportedFilesystems.ext4 = true;
    boot.initrd.availableKernelModules = [
      # /var's LUKS. dm_crypt needs encrypted_keys, whose init needs
      # cbc(aes): without cbc (a module on x86_64)
      # neither loads and /var never opens.
      "dm_crypt"
      "xts"
      "cbc"
    ]
    # dm-crypt takes its AES when /var opens, here: the hardware one, or
    # /var runs on the generic AES for good.
    ++ lib.optionals pkgs.stdenv.hostPlatform.isx86_64 [ "aesni_intel" ]
    ++ [
      # The ISO, on a CD-ROM or a BMC's virtual media (USB).
      "isofs"
      "usb_storage"
      "uas"
      # A node in a VM (Proxmox, KVM): its disk is virtio. Modules on
      # x86_64, and NixOS's default initrd modules don't have them; the VM
      # tests didn't notice because their VMs add them to the initrd.
      "virtio_pci"
      "virtio_blk"
      "virtio_scsi"
    ];

    # Booted from the ISO (anastro.iso=<volume ID> on the command line), the
    # initrd mounts it by its volume ID and attaches its store and hash tree
    # as loop devices, which these rules name for its UKI's
    # systemd.verity_usr_{data,hash}=; dm-verity checks them against the
    # root hash as it would partitions. Files, not partitions: Linux sees
    # none on a CD-ROM, and a volume ID finds the ISO the same way on a
    # CD-ROM and on a USB stick. Nothing else names them, so an installed
    # node (finding its store by the root hash's UUIDs) never mounts its
    # store from an ISO left attached. In the system too, so the names stay;
    # by the name losetup gave the kernel (lo_file_name), since the backing
    # file's path, from the initrd's mount, reads as /store/… there.
    services.udev.extraRules = isoRules;
    boot.initrd.services.udev.rules = isoRules;

    boot.initrd.systemd = {
      services.anastro-iso = {
        description = "Attach the store from the installer ISO";
        requiredBy = [ "systemd-veritysetup@usr.service" ];
        before = [ "systemd-veritysetup@usr.service" ];
        after = [ "systemd-udev-trigger.service" ];
        unitConfig = {
          DefaultDependencies = false;
          ConditionKernelCommandLine = "anastro.iso";
        };
        serviceConfig = {
          Type = "oneshot";
          RemainAfterExit = true;
        };
        script = ''
          set -f
          read -r cmdline </proc/cmdline
          for w in $cmdline; do
            case $w in anastro.iso=*) label=''${w#anastro.iso=} ;; esac
          done
          udevadm wait --timeout=120 "/dev/disk/by-label/$label"
          mkdir -p ${isoMount}
          mount -t iso9660 -o ro "/dev/disk/by-label/$label" ${isoMount}
          losetup --read-only --find ${isoMount}/store/store.raw
          losetup --read-only --find ${isoMount}/store/verity.raw
        '';
      };
      extraBin.losetup = "${pkgs.util-linux}/bin/losetup";

      # On the installer (anastro.installer on its kernel command line)
      # nothing below happens: /var stays on the root's tmpfs, and its disk is
      # left as is.

      # /var, from the partition the first boot makes.
      contents."/etc/systemd/system-generators/anastro-var".source =
        pkgs.writeScript "anastro-var-generator" ''
          #!/bin/sh
          read -r cmdline </proc/cmdline
          case " $cmdline " in *" anastro.installer "*) exit 0 ;; esac
          # A new version (a counted boot) that can't open /var reboots, so
          # systemd-boot falls back to the one before.
          failure=
          if [ -e /sys/firmware/efi/efivars/LoaderBootCountPath-4a67b082-0a4c-41cf-b6c7-440b29bb8c4f ]; then
            failure=FailureAction=reboot
          fi
          # Sealed by the TPM to the Secure Boot state (PCR 7) and the signed
          # PCR 11 policy, once enter-initrd is measured: no passphrase to fall
          # back to.
          cat >"$1/systemd-cryptsetup@var.service" <<EOF
          [Unit]
          DefaultDependencies=no
          BindsTo=dev-disk-by\x2dpartlabel-var.device
          After=dev-disk-by\x2dpartlabel-var.device systemd-repart.service tpm2.target systemd-pcrphase-initrd.service
          $failure
          [Service]
          Type=oneshot
          RemainAfterExit=yes
          ExecStart=/bin/systemd-cryptsetup attach var /dev/disk/by-partlabel/var - tpm2-device=auto,headless=true
          EOF
          cat >"$1/sysroot-var.mount" <<EOF
          [Unit]
          Before=initrd-fs.target
          Requires=systemd-cryptsetup@var.service
          After=systemd-cryptsetup@var.service
          [Mount]
          What=/dev/mapper/var
          Where=/sysroot/var
          Type=ext4
          EOF
          mkdir -p "$1/initrd-fs.target.requires"
          ln -s ../sysroot-var.mount "$1/initrd-fs.target.requires/sysroot-var.mount"
        '';

      # The first boot gives the rest of the disk to /var, on the disk the
      # node booted from.
      repart = {
        enable = true;
        device = "/run/anastro-disk";
        extraArgs = tpm2Args;
      };
      services.systemd-repart = {
        requires = lib.mkForce [ "anastro-disk.service" ];
        after = lib.mkForce [ "anastro-disk.service" ];
        unitConfig.ConditionKernelCommandLine = "!anastro.installer";
      };
      # The disk with the ESP systemd-boot booted from: an installer's store
      # partitions may be on another.
      services.anastro-disk = {
        description = "Find the disk the node booted from";
        after = [ "systemd-udev-trigger.service" ];
        unitConfig = {
          DefaultDependencies = false;
          ConditionKernelCommandLine = "!anastro.installer";
        };
        serviceConfig = {
          Type = "oneshot";
          RemainAfterExit = true;
        };
        script = ''
          uuid=$(tail -c +5 /sys/firmware/efi/efivars/LoaderDevicePartUUID-4a67b082-0a4c-41cf-b6c7-440b29bb8c4f | tr -d '\000' | tr A-F a-f)
          udevadm wait --timeout=120 "/dev/disk/by-partuuid/$uuid"
          part=$(readlink -f "/dev/disk/by-partuuid/$uuid")
          disk=$(readlink -f "/sys/class/block/''${part##*/}")
          disk=''${disk%/*}
          ln -sfn "/dev/''${disk##*/}" /run/anastro-disk
        '';
      };
      extraBin."mkfs.ext4" = "${pkgs.e2fsprogs}/bin/mkfs.ext4";
      extraBin.systemd-cryptsetup = "${config.boot.initrd.systemd.package}/bin/systemd-cryptsetup";
      # How systemd-cryptsetup unseals a key from the TPM.
      storePaths = [
        "${config.boot.initrd.systemd.package}/lib/cryptsetup/libcryptsetup-token-systemd-tpm2.so"
      ]
      ++ lib.optional secureBootEnabled pcrPublicKey;

      # PCR 11 gets enter-initrd, and leave-initrd at the switch to the
      # system, as the signed policy has them. The UKI's signatures and public
      # key, which systemd-stub put in /.extra, are copied to /run/systemd for
      # the system too (anastro-var-epoch unlocks with them).
      tpm2.pcrphases.enable = secureBootEnabled;
      tmpfiles.settings."20-systemd-stub" = lib.mkIf secureBootEnabled {
        "/run/systemd/tpm2-pcr-signature.json".C = {
          mode = "0444";
          argument = "/.extra/tpm2-pcr-signature.json";
        };
        "/run/systemd/tpm2-pcr-public-key.pem".C = {
          mode = "0444";
          argument = "/.extra/tpm2-pcr-public-key.pem";
        };
      };

      # The root is a tmpfs, so keep the machine ID on /var: otherwise every
      # boot is a first boot, and systemd-creds won't keep its host key there.
      services.anastro-machine-id = {
        description = "Machine ID from /var";
        wantedBy = [ "initrd.target" ];
        # /etc is an overlay (perlless): write into it, not under it.
        after = [ "sysroot-etc.mount" ];
        before = [ "initrd-switch-root.target" ];
        unitConfig = {
          DefaultDependencies = false;
          RequiresMountsFor = "/sysroot/var";
          ConditionKernelCommandLine = "!anastro.installer";
        };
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
    # Slot A is the image's store and hash partitions, the store grown to the
    # slot size; slot B starts empty, for the first upgrade to fill
    # (systemd-sysupdate). The same layout as the installer's (payload).
    systemd.repart.partitions = {
      "00-esp".Type = "esp";
      "10-store-verity-a" = {
        Type = "usr-verity";
        SizeMinBytes = veritySize;
        SizeMaxBytes = veritySize;
      };
      "20-store-a" = {
        Type = "usr";
        SizeMinBytes = cfg.slotSize;
        SizeMaxBytes = cfg.slotSize;
      };
      "21-store-verity-b" = {
        Type = "usr-verity";
        Label = "_empty";
        SizeMinBytes = veritySize;
        SizeMaxBytes = veritySize;
      };
      "22-store-b" = {
        Type = "usr";
        Label = "_empty";
        SizeMinBytes = cfg.slotSize;
        SizeMaxBytes = cfg.slotSize;
      };
      "30-var" = {
        Type = "var";
        Format = "ext4";
        Label = "var";
        Encrypt = "tpm2";
      };
    };

    # For systemd-sysupdate's new UKIs and systemd-bless-boot.
    fileSystems."/efi" = {
      device = "/dev/disk/by-partlabel/ESP";
      fsType = "vfat";
      options = [
        "umask=0077"
        "x-systemd.automount"
        "noauto"
      ];
    };

    # A release: the UKI and the store slot's contents, as systemd-sysupdate
    # writes them (POST /v1/upgrade). The partition images' names carry the
    # UUIDs their partitions take, which systemd finds them by.
    system.build.release =
      pkgs.runCommand "anastro-release-${cfg.version}"
        {
          nativeBuildInputs = [
            pkgs.jq
            pkgs.python3
          ];
        }
        ''
          ${verityVars}
          img=${config.system.build.intermediateImage}/${config.image.baseName}
          mkdir $out
          touch $out/${if cfg.development then "DEVELOPMENT-ONLY-UNSIGNED" else "UNSIGNED-SIGNING-INPUT"}
          cp ${config.system.build.uki}/${ukiFile} $out/
          cp $img.store.raw $out/anastro_${cfg.version}_$datauuid.store.raw
          # The hash partition's image without the zeros after its hash tree,
          # which fills a few MB of it: dm-verity reads no further.
          python3 - $img.verity.raw $out/anastro_${cfg.version}_$hashuuid.verity.raw <<'EOF'
          import sys
          data = open(sys.argv[1], "rb").read()
          end = -(-len(data.rstrip(b"\0")) // 4096) * 4096
          open(sys.argv[2], "wb").write(data[:end])
          EOF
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
        if [ -e /etc/anastro/production-image ] && ! systemctl is-active --quiet anastro-image-security.service; then
          echo "production image security verification failed" >&2
          exit 1
        fi
        for _ in $(seq 1 300); do
          [ -e /run/anastro/healthy ] && exit 0
          sleep 1
        done
        echo "the node didn't get healthy in 5 minutes" >&2
        exit 1
      '';
    };

    # systemd-bless-boot runs at boot-complete.target, after anastro-healthy.
    # Record the immutable image order only after that service has succeeded.
    # This unit also runs on later boots, so a crash after blessing but before
    # the durable rename retries without weakening the floor.
    systemd.services.anastro-release-floor = lib.mkIf production {
      description = "Persist the highest healthy, blessed Anastro release";
      requiredBy = [ "multi-user.target" ];
      requires = [
        "boot-complete.target"
        "systemd-bless-boot.service"
      ];
      after = [
        "boot-complete.target"
        "systemd-bless-boot.service"
        "local-fs.target"
      ];
      before = [ "anastro-var-epoch.service" ];
      unitConfig.ConditionKernelCommandLine = "!anastro.installer";
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
        UMask = "0077";
        ExecStart = lib.escapeShellArgs [
          anastrod
          "bless-release"
          "--current-metadata"
          "/etc/anastro/production-image"
          "--floor"
          "${nodeStateDir}/release-floor.json"
          "--booted-uki"
          "/efi/EFI/Linux/anastro_${cfg.version}.efi"
        ];
      };
    };

    # Downgrades: once this boot is complete (blessed, or not a new version),
    # /var's key sealed for an earlier epoch is sealed again for this one,
    # which no earlier release's UKI is signed for. systemd-cryptenroll checks
    # the new slot opens with this UKI's signatures before the old one goes.
    systemd.services.anastro-var-epoch = lib.mkIf secureBootEnabled {
      description = "Seal /var's key to this image's epoch";
      wantedBy = [ "multi-user.target" ];
      requires = [ "boot-complete.target" ] ++ lib.optional production "anastro-release-floor.service";
      after = [
        "boot-complete.target"
        "systemd-bless-boot.service"
        "local-fs.target"
        "tpm2.target"
      ] ++ lib.optional production "anastro-release-floor.service";
      conflicts = [ "shutdown.target" ];
      before = [ "shutdown.target" ];
      unitConfig = {
        # Else multi-user.target waits for it, so for the node to be healthy.
        DefaultDependencies = false;
        ConditionKernelCommandLine = "!anastro.installer";
      };
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
      };
      path = [
        pkgs.cryptsetup
        pkgs.jq
        config.systemd.package
      ];
      script = ''
        var=/dev/disk/by-partlabel/var
        # The lowest epoch a TPM key slot is sealed to; 0 for PCR 7 alone.
        sealed=$(cryptsetup luksDump --dump-json-metadata "$var" | jq '
          [.tokens[] | select(.type == "systemd-tpm2")
            | (.tpm2_pubkey_ref // "") | ltrimstr("anastro-epoch-") | tonumber? // 0]
          | min // 0')
        if [ "$sealed" -eq 0 ]; then
          echo "refusing to migrate PCR7-only /var in place; reinstall the node with a production image" >&2
          exit 1
        fi
        if [ "$sealed" -ge ${toString cfg.epoch} ]; then
          exit 0
        fi
        echo "sealing /var's key to epoch ${toString cfg.epoch} (from $sealed): no earlier release opens it now"
        systemd-cryptenroll "$var" --unlock-tpm2-device=auto --tpm2-device=auto \
          ${lib.escapeShellArgs tpm2Args} \
          --tpm2-signature=/run/systemd/tpm2-pcr-signature.json --wipe-slot=tpm2
      '';
    };
  };
}
