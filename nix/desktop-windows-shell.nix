# Linux tools for `bash desktop/build-windows.sh`, using the repo's nixpkgs pin.
let
  flake = builtins.getFlake (toString ../.);
  pkgs = import flake.inputs.nixpkgs { system = builtins.currentSystem; };
in
pkgs.mkShell {
  packages = with pkgs; [
    gcc
    rustup
    cargo-xwin
    cargo-tauri
    nsis
    llvmPackages.clang-unwrapped
    llvmPackages.bintools-unwrapped
    lld
    pkg-config
    libayatana-appindicator
    gtk3
  ];
}
