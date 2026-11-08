# The base guest image (§2.3, §14.2): what a machine's microVM boots under
# Cloud Hypervisor. `base` is the directory the host agent takes:
#   kernel      Image (aarch64) or vmlinux (x86_64), for --kernel
#   rootfs.img  the read-only root, erofs, for the first --disk (/dev/vda)
#   cmdline     the kernel command line, for --cmdline; the host agent adds
#               `ip=`, `anastro.hostname=` and `anastro.dns=` (init.rs)
{ pkgs }:

let
  inherit (pkgs) lib;
  kernel = pkgs.callPackage ./kernel.nix { };
  agent = pkgs.callPackage ./agent.nix { };
  rootfs = pkgs.callPackage ./rootfs.nix { inherit agent; };
  console = if pkgs.stdenv.hostPlatform.isx86 then "ttyS0" else "ttyAMA0";
  cmdline = lib.concatStringsSep " " [
    "console=${console}"
    "root=/dev/vda"
    "ro"
    "rootfstype=erofs"
    "init=/usr/bin/anastro-guest"
    "panic=-1"
  ];
  base = pkgs.runCommand "anastro-guest-base" { passthru = { inherit kernel agent rootfs; }; } ''
    mkdir $out
    ln -s ${kernel}/${kernel.file} $out/kernel
    ln -s ${rootfs} $out/rootfs.img
    printf '%s' ${lib.escapeShellArg cmdline} > $out/cmdline
  '';
in
{
  inherit
    kernel
    agent
    rootfs
    base
    ;

  # The KVM test lane's container (nix/guest/kvm.sh): Cloud Hypervisor,
  # virtiofsd and the guest image, named by the environment testvm.rs reads.
  kvmImage = pkgs.dockerTools.buildLayeredImage {
    name = "anastro-kvm";
    contents = [
      pkgs.bashInteractive
      pkgs.coreutils
      pkgs.cloud-hypervisor
      pkgs.virtiofsd
    ];
    extraCommands = "mkdir -m 1777 tmp";
    config = {
      Env = [
        "PATH=/bin"
        "ANASTRO_GUEST_BASE=${base}"
        "CLOUD_HYPERVISOR=${lib.getExe pkgs.cloud-hypervisor}"
        "VIRTIOFSD=${lib.getExe pkgs.virtiofsd}"
      ];
      WorkingDir = "/tmp";
    };
  };
}
