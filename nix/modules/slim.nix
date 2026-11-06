# What the node image leaves out (§3.1, §3.3): docs, Perl, interactive
# conveniences, kernel modules a server never loads, and a second copy of the
# kernel and initrd.
{
  config,
  lib,
  pkgs,
  modulesPath,
  options,
  ...
}:

let
  kernel = config.boot.kernelPackages.kernel;
  # The kernel's modules without what a server never loads: sound, video
  # capture, Wi-Fi and Bluetooth, sensors, and GPU drivers other than the
  # console's (simpledrm, the BMC's ast and mgag200, virtio, hyperv).
  modules =
    pkgs.runCommand "linux-${kernel.modDirVersion}-modules-node" { nativeBuildInputs = [ pkgs.kmod ]; }
      ''
        cp -a ${lib.getOutput "modules" kernel}/. $out
        chmod -R u+w $out
        cd $out/lib/modules/${kernel.modDirVersion}/kernel
        rm -rf sound drivers/media drivers/staging drivers/iio drivers/comedi \
          drivers/infiniband drivers/net/wireless drivers/net/can drivers/bluetooth \
          net/bluetooth net/mac80211 net/wireless drivers/input/joystick \
          drivers/input/touchscreen drivers/input/tablet drivers/isdn drivers/nfc net/nfc
        for d in drivers/gpu/drm/*/; do
          case "$(basename "$d")" in
            tiny | ast | mgag200 | virtio | hyperv | display | scheduler | ttm) ;;
            *) rm -rf "$d" ;;
          esac
        done
        depmod -b $out ${kernel.modDirVersion}
      '';
in
{
  imports = [
    "${modulesPath}/profiles/image-based-appliance.nix"
    "${modulesPath}/profiles/perlless.nix"
  ];

  # Nobody logs in (§3.3): the node API is the way in.
  users.allowNoPasswordLogin = true;

  # The kernel and initrd are in the UKI on the ESP; the store doesn't need
  # another copy. Servers describe their hardware with ACPI: no device trees.
  hardware.deviceTree.enable = false;
  # nixos-init still reads boot.json (for /etc), so it names the UKI instead.
  boot.bootspec.writer = lib.mkForce ''
    ${options.boot.bootspec.writer.default}
    ${lib.getExe pkgs.buildPackages.jq} --arg uki "/efi/EFI/Linux/${config.system.boot.loader.ukiFile}" \
      '."org.nixos.bootspec.v1".kernel = $uki | del(."org.nixos.bootspec.v1".initrd)' \
      "$out/boot.json" > boot.json
    mv boot.json "$out/boot.json"
  '';
  system.systemBuilderCommands = lib.mkAfter "rm -f $out/kernel $out/initrd";
  system.modulesTree = lib.mkForce ([ modules ] ++ config.boot.extraModulePackages);

  # D-Bus with the system's own systemd, not a second one.
  services.dbus = {
    dbusPackage = pkgs.dbus.override { systemdMinimal = config.systemd.package; };
    brokerPackage = pkgs.dbus-broker.override { systemd = config.systemd.package; };
  };

  programs.nano.enable = false;
  boot.enableContainers = false;
  security.sudo.enable = false;
  fonts.fontconfig.enable = false;
  programs.less.lessopen = null;
  services.lvm.enable = false;
  # Device-mapper's udev rules, without LVM's services: without them
  # libcryptsetup waits forever for udev to finish with a new device (/var).
  services.udev.packages = [ pkgs.lvm2.out ];
  boot.bcache.enable = false;
}
