# anastro-guest for the guest image, against the same glibc as the rest of
# its root.
{
  lib,
  rustPlatform,
}:

let
  fs = lib.fileset;
in
rustPlatform.buildRustPackage {
  pname = "anastro-guest";
  version = (lib.importTOML ../../Cargo.toml).workspace.package.version;

  src = fs.toSource {
    root = ../..;
    fileset = fs.unions [
      ../../Cargo.toml
      ../../Cargo.lock
      ../../crates
    ];
  };
  cargoLock.lockFile = ../../Cargo.lock;

  cargoBuildFlags = [
    "-p"
    "anastro-guest"
    "--bin"
    "anastro-guest"
    "--bin"
    "git-credential-anastro"
    "--bin"
    "anastro-secret"
  ];
  doCheck = false;

  meta = {
    description = "Anastro's guest agent and init";
    license = lib.licenses.asl20;
    mainProgram = "anastro-guest";
    platforms = lib.platforms.linux;
  };
}
