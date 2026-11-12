# anastrod and anastroctl as Bazel cross-builds them for a node (static,
# musl, the web UI embedded: //crates/anastrod:anastrod_node), in the shape
# of nix/package.nix, for a dev image that skips the Nix build of the Rust:
# `just iso <arch>` (docs/bazel.md, "Images"). Releases build nix/package.nix.
{
  lib,
  stdenv,
  runCommand,
  file,
  dir,
}:

let
  arch = {
    x86_64 = "x86-64";
    aarch64 = "ARM aarch64";
  }.${stdenv.hostPlatform.parsed.cpu.name};
in
runCommand "anastro-${(lib.importTOML ../Cargo.toml).workspace.package.version}-prebuilt"
  {
    nativeBuildInputs = [ file ];
    outputs = [
      "out"
      "ctl"
    ];
    meta.mainProgram = "anastrod";
  }
  ''
    for b in anastrod anastroctl; do
      file -L ${dir}/$b | grep -q 'ELF 64-bit.*${arch}.*statically linked' ||
        { echo "${dir}/$b is not a static ${arch} Linux binary" >&2; exit 1; }
    done
    install -Dm755 ${dir}/anastrod $out/bin/anastrod
    install -Dm755 ${dir}/anastroctl $ctl/bin/anastroctl
  ''
