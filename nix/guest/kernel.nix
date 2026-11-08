# The guest kernel: `allnoconfig` plus the fragments in kernel/, everything
# built in, so Cloud Hypervisor boots it directly with no initrd. `Image` on
# aarch64, `vmlinux` (PVH) on x86_64.
{
  lib,
  stdenv,
  linux,
  bc,
  bison,
  flex,
  perl,
  elfutils,
  python3Minimal,
}:

let
  arch = stdenv.hostPlatform.linuxArch;
  fragment = lib.concatStrings [
    (builtins.readFile ./kernel/common.config)
    (builtins.readFile ./kernel/${stdenv.hostPlatform.parsed.cpu.name}.config)
  ];
  file = if stdenv.hostPlatform.isx86 then "vmlinux" else "Image";
in
stdenv.mkDerivation {
  pname = "anastro-guest-kernel";
  inherit (linux) version src;

  nativeBuildInputs = [
    bc
    bison
    flex
    perl
    elfutils
    python3Minimal
  ];
  depsBuildBuild = [ stdenv.cc ];

  inherit fragment;
  passAsFile = [ "fragment" ];
  makeFlags = [ "ARCH=${arch}" ];
  enableParallelBuilding = true;
  # The kernel's own flags; nixpkgs' hardening ones don't belong in it.
  hardeningDisable = [ "all" ];

  postPatch = ''
    patchShebangs scripts
  '';

  configurePhase = ''
    runHook preConfigure
    make ARCH=${arch} KCONFIG_ALLCONFIG=$fragmentPath allnoconfig
    # A symbol whose dependencies aren't met is silently dropped: refuse that.
    missing=0
    while IFS= read -r line; do
      case "$line" in CONFIG_*=*) ;; *) continue ;; esac
      if ! grep -qxF "$line" .config; then
        echo "not in the final config: $line" >&2
        missing=1
      fi
    done < $fragmentPath
    [ $missing = 0 ]
    runHook postConfigure
  '';

  buildFlags = [ file ];

  installPhase = ''
    runHook preInstall
    mkdir -p $out
    cp ${if file == "Image" then "arch/${arch}/boot/Image" else "vmlinux"} $out/${file}
    cp .config $out/config
    runHook postInstall
  '';

  passthru = { inherit file; };

  meta = {
    description = "Linux for Anastro machines under Cloud Hypervisor";
    license = lib.licenses.gpl2Only;
    platforms = [
      "aarch64-linux"
      "x86_64-linux"
    ];
  };
}
