# One QEMU VM per node of an Anastro config repo, on a shared virtual network
# (eth1, 192.168.1.<n>, nodes numbered in name order), via the NixOS test framework.
# The same definition backs the VM tests (nix/tests) and the local dev cluster
# (`dev = true`, driven by nix/dev/cluster.sh).
#
# Every node runs the same config-free image (nix/modules/anastro.nix) and gets
# its config the way real hardware would (§4.4): in tests, a read-only ANASTROCFG
# disk holding its signed config, or none (`seedDisks = false`), leaving the node
# in maintenance mode for the test to apply one (§3.4); in the dev cluster, a
# file that `just cluster up` signs into the shared directory.
{
  pkgs,
  name,
  configDir,
  testScript ? "",
  dev ? false,
  seedDisks ? true,
  # Boot each node from the installer (nix/modules/image.nix) with an empty
  # disk to install to, rather than from a copy of the installed image: true
  # for the USB stick's image, "iso" for the ISO as a CD-ROM (BMC virtual
  # media).
  installer ? false,
  # Machines besides the cluster's nodes, numbered after them.
  extraNodes ? { },
  # Later image versions to upgrade to (§9.3): version -> a module changing
  # the image. Each is the first node's image at that version, served to the
  # test script as RELEASES[version] (a directory of release artifacts).
  releases ? { },
}:

let
  inherit (pkgs) lib;
  nodeNames = lib.sort lib.lessThan (
    map (lib.removeSuffix ".toml") (
      lib.attrNames (
        lib.filterAttrs (f: t: t == "regular" && lib.hasSuffix ".toml" f) (
          builtins.readDir (configDir + "/nodes")
        )
      )
    )
  );
  nodeAddr =
    n:
    lib.head (
      lib.splitString "/" (
        lib.head
          (lib.head
            (builtins.fromTOML (builtins.readFile (configDir + "/nodes/${n}.toml"))).node.network.interfaces
          ).addresses
      )
    );

  # A deterministic seed scoped to this NixOS test. Production config
  # validation rejects the old published fixture keys.
  operatorKey = builtins.hashString "sha256" "anastro-vm-test-operator:${name}";
  operatorKeyBytes = lib.concatMapStrings (i: "\\x" + lib.substring (i * 2) 2 operatorKey) (
    lib.range 0 31
  );
  anastroctl = lib.getExe' (pkgs.callPackage ./package.nix { }).ctl "anastroctl";
  testConfigDir = pkgs.runCommand "anastro-test-config-${name}" { nativeBuildInputs = [ pkgs.openssl ]; } ''
    cp -R ${configDir} $out
    chmod -R u+w $out
    printf '${operatorKeyBytes}' > operator.key
    public=$(${anastroctl} --operator-key operator.key cluster key operator)
    substituteInPlace $out/anastro.toml \
      --replace-fail GENERATE_WITH_ANASTROCTL_CLUSTER_KEY_OPERATOR "$public"
    ${anastroctl} -C $out --identity ${./dev/age.key} cluster bundle init
  '';
  seedDisk =
    node:
    pkgs.runCommand "anastrocfg-${name}-${node}"
      {
        nativeBuildInputs = [
          pkgs.dosfstools
          pkgs.mtools
        ];
      }
      ''
        printf '${operatorKeyBytes}' > operator.key
        ${anastroctl} -C ${testConfigDir} --operator-key operator.key \
          cluster config sign -n ${node} --issued-at 1 -o config.json
        truncate -s 4M $out
        mkfs.vfat -n ANASTROCFG $out
        mcopy -i $out config.json ::config.json
      '';

  # A node's machine, from its node file.
  nodeModule =
    node:
    { config, ... }:
    {
      imports = [
        ./modules/anastro.nix
      ]
      ++ (
        if dev then
          [ ./dev/node.nix ]
        else
          [
            ./modules/image.nix
            {
              # Signed with the dev keys (public: VMs only); systemd-boot
              # enrolls them on the first boot, the firmware being in setup mode.
              anastro.image.secureBoot = {
                publicKeys = ./dev/secureboot/public;
                # systemd-boot doesn't tell an aarch64 VM from hardware.
                enroll = "force";
              };
            }
          ]
      );
      services.anastro.enable = true;
      anastro.image.generation = lib.mkDefault 1;
      # The tests' operator works from the nodes.
      environment.systemPackages = [
        (config.services.anastro.package.ctl or config.services.anastro.package)
      ];

      # Tests boot the node image from a disk (nix/modules/image.nix), the
      # first node's for every node: see bootFromImage. The dev cluster
      # boots its kernel directly, for quick rebuilds.
      virtualisation.directBoot.enable = lib.mkIf (!dev) false;
      virtualisation.mountHostNixStore = lib.mkIf (!dev) false;
      virtualisation.useEFIBoot = lib.mkIf (!dev) true;
      virtualisation.fileSystems = lib.mkIf (!dev) (lib.mkVMOverride { });

      assertions = [
        {
          assertion = nodeAddr node == config.networking.primaryIPAddress;
          message = "nodes/${node}.toml: address must be ${config.networking.primaryIPAddress} (192.168.1.<n>, nodes numbered in name order)";
        }
      ];

      # machined configures eth1 from the node file, not the test framework.
      networking.interfaces = lib.mkForce { };

      virtualisation.qemu.options = lib.optionals (!dev && seedDisks) [
        "-drive if=none,id=anastrocfg,format=raw,readonly=on,file=${seedDisk node}"
        "-device virtio-blk-pci,drive=anastrocfg"
      ];
      systemd.services.anastro-machined.environment = lib.mkIf dev {
        ANASTRO_CONFIG_SEED = "/anastro-dev/seeds/${node}.json";
      };

      # The dev age identity, which decrypts the clusters' secrets.age for
      # `anastroctl cluster unseal` (§8). Publicly known: VMs only.
      environment.etc."anastro-dev/age.key".source = ./dev/age.key;
      # The dev PCR key, for tests that sign PCR 11 values as a UKI would.
      environment.etc."anastro-dev/tpm2-pcr-private-key.pem" = lib.mkIf (!dev) {
        source = ./dev/secureboot/private/tpm2-pcr-private-key.pem;
      };
    };
in
pkgs.testers.runNixOSTest {
  name = "anastro-${name}";
  # The HA suite upgrades the OS, restores from scratch and upgrades Postgres.
  globalTimeout = 2 * 60 * 60;

  defaults =
    { config, pkgs, ... }:
    {
      virtualisation = {
        memorySize = 2048;
        cores = 2;
      };

      environment.systemPackages = [
        pkgs.curl
        pkgs.jq
        # For checking /var's LUKS header and TPM policy.
        pkgs.cryptsetup
        pkgs.openssl
      ];

      # The operator's checkout, with a key created only for this test.
      environment.etc."anastro-repo".source = if dev then configDir else testConfigDir;
    };

  nodes =
    lib.genAttrs nodeNames nodeModule
    # Never started: named v<version> to sort after the cluster's nodes and
    # extraNodes, keeping their addresses.
    // lib.mapAttrs' (
      version: module:
      lib.nameValuePair "v${version}" {
        imports = [
          (nodeModule (lib.head nodeNames))
          module
        ];
        anastro.image.version = version;
        assertions = lib.mkForce [ ];
      }
    ) releases
    // extraNodes;

  testScript =
    { nodes, ... }:
    let
      first = nodes.${lib.head nodeNames};
      # These checked-in VM keys are intentionally public test fixtures. Keep
      # their build-time use here, outside the production image module.
      signForTest =
        node: kind: source:
        pkgs.runCommand "anastro-test-signed-${kind}-${node.anastro.image.version}"
          { nativeBuildInputs = [ node.system.build.secureBootSign ]; }
          ''
            mkdir private
            cp ${./dev/secureboot/private}/db.key ${./dev/secureboot/private}/tpm2-pcr-private-key.pem private/
            chmod 0600 private/*
            anastro-secureboot-sign "$PWD/private" ${kind} ${source} $out
          '';
      signedImage = signForTest first "image" first.system.build.image;
      signedInstaller = signForTest first "installer" first.system.build.installer;
      signedIso = signForTest first "iso" first.system.build.iso;
      signedReleases = lib.mapAttrs (
        version: _: signForTest nodes."v${version}" "release" nodes."v${version}".system.build.release
      ) releases;
    in
    lib.optionalString (!dev) ''
      import os
      import subprocess


      INSTALLER: str | None = ${
        if installer == "iso" then
          ''"iso"''
        else if installer then
          ''"disk"''
        else
          "None"
      }
      # Machines that start without the installer from now on.
      DETACHED: set[str] = set()


      def boot_from_image(machine):
          """Boot `machine` from its own copy-on-write copy of the node image,
          kept across restarts and reboots. With INSTALLER, its disk starts
          empty and the installer is a second, read-only one (a CD-ROM for the
          ISO), which the firmware boots from until the first holds a system;
          once its name is in DETACHED, it starts without."""
          start = machine.start

          def start_from_image(*args, **kwargs):
              if machine.booted:
                  return
              disk = machine.state_dir / "disk.qcow2"
              if not disk.exists():
                  backing = [] if INSTALLER else [
                      "-F", "raw", "-b", "${signedImage}/${first.image.filePath}",
                  ]
                  subprocess.run(
                      ["${first.virtualisation.qemu.package}/bin/qemu-img", "create", "-f", "qcow2"]
                      + backing
                      + [str(disk), "12G"],
                      check=True,
                  )
              os.environ["NIX_DISK_IMAGE"] = str(disk)
              # A TPM, for /var's key (virtualisation.tpm would run the guest's
              # tpm2-tools on the host). It keeps its state across restarts, and
              # stops when QEMU does.
              tpm = machine.state_dir / "tpm"
              tpm.mkdir(exist_ok=True)
              subprocess.run(
                  [
                      "${lib.getExe first.virtualisation.tpm.package}", "socket", "--tpm2", "--daemon",
                      "--terminate", "--flags", "not-need-init", "--tpmstate", f"dir={tpm}",
                      "--ctrl", f"type=unixio,path={tpm}/ctrl", "--pid", f"file={tpm}/pid",
                  ],
                  check=True,
              )
              os.environ["QEMU_OPTS"] = (
                  f"-chardev socket,id=tpm,path={tpm}/ctrl -tpmdev emulator,id=tpm,chardev=tpm"
                  " -device ${first.virtualisation.tpm.deviceModel},tpmdev=tpm"
              )
              if INSTALLER == "disk" and machine.name not in DETACHED:
                  os.environ["QEMU_OPTS"] += (
                      " -drive if=none,id=installer,format=raw,readonly=on,"
                      "file=${
                        lib.optionalString (installer == true) "${signedInstaller}/anastro-installer.raw"
                      }"
                      " -device virtio-blk-pci,drive=installer,bootindex=2"
                  )
              if INSTALLER == "iso" and machine.name not in DETACHED:
                  os.environ["QEMU_OPTS"] += (
                      " -drive if=none,id=installer,media=cdrom,format=raw,readonly=on,"
                      "file=${
                        lib.optionalString (
                          installer == "iso"
                        ) "${signedIso}/anastro-installer_${first.anastro.image.version}.iso"
                      }"
                      " -device virtio-scsi-pci,id=installer-scsi"
                      " -device scsi-cd,bus=installer-scsi.0,drive=installer,bootindex=2"
                  )
              try:
                  start(*args, **kwargs)
              finally:
                  del os.environ["NIX_DISK_IMAGE"]
                  os.environ.pop("QEMU_OPTS", None)

          machine.start = start_from_image


      for machine in [${lib.concatStringsSep ", " nodeNames}]:
          boot_from_image(machine)


      def reconnect(m):
          """The driver lost the shell to a reboot the node did itself. Once the
          node is up for good, take the new shell, and drain what earlier boots left
          on the console."""
          m.connected = False
          m.connect()
          # After several reboots the shell's socket still holds what earlier boots
          # wrote; drop it, or it's taken for the next command's output.
          m.shell.setblocking(False)
          try:
              while m.shell.recv(65536):
                  pass
          except BlockingIOError:
              pass
          finally:
              m.shell.setblocking(True)
          m.succeed("true")


      def rebooted(m):
          """The node was told to reboot and replied first: wait until the reboot
          takes its shell, then take the new one."""
          import time
          while True:
              try:
                  m.execute("true", timeout=5)
              except Exception:
                  break
              time.sleep(0.5)
          # The shell answers again once the new boot is up: until then a
          # connect sees it closed.
          for _ in range(300):
              try:
                  reconnect(m)
                  return
              except Exception:
                  time.sleep(1)
          reconnect(m)


      RELEASES = {${
        lib.concatStringsSep ", " (lib.mapAttrsToList (v: _: ''"${v}": "${signedReleases.${v}}"'') releases)
      }}

      # Only the generated NixOS test script receives this deterministic seed.
      OPERATOR_KEY = "${operatorKey}"

    ''
    + testScript;
}
