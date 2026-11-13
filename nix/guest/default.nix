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
  image =
    name: rootfs: guestKernel:
    pkgs.runCommand name
      {
        passthru = {
          kernel = guestKernel;
          inherit agent rootfs;
        };
      }
      ''
        mkdir $out
        ln -s ${guestKernel}/${guestKernel.file} $out/kernel
        ln -s ${rootfs} $out/rootfs.img
        printf '%s' ${lib.escapeShellArg cmdline} > $out/cmdline
      '';
  base = image "anastro-guest-base" rootfs kernel;
in
{
  inherit
    kernel
    agent
    rootfs
    base
    ;

  # A Nix environment (`Environment::Nix`, §14.2): the base image with more
  # packages in its root. A flake output of this is what a machine's
  # `environment = { kind = "nix", flake = "…#name" }` names; the host agent
  # fetches it from a substituter.
  environment =
    {
      name ? "anastro-guest-env",
      packages ? [ ],
      guestKernel ? kernel,
      firmware ? [ ],
    }:
    image name (pkgs.callPackage ./rootfs.nix {
      inherit agent;
      extraPackages = packages;
      inherit firmware;
    }) guestKernel;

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
