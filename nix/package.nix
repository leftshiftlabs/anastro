{
  lib,
  callPackage,
  rustPlatform,
  gitRev ? null,
  web ? callPackage ./web.nix { },
}:

let
  fs = lib.fileset;
in
rustPlatform.buildRustPackage {
  pname = "anastro";
  version = (lib.importTOML ../Cargo.toml).workspace.package.version;

  src = fs.toSource {
    root = ../.;
    fileset = fs.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../crates
      # The agents client is generated from it at build time (§14.9).
      ../api/openapi/agents.json
    ];
  };
  cargoLock.lockFile = ../Cargo.lock;

  cargoBuildFlags = [
    "-p"
    "anastrod"
    "-p"
    "anastroctl"
  ];
  # anastrod for nodes; anastroctl, for operators, on its own.
  outputs = [
    "out"
    "ctl"
  ];
  postInstall = ''
    mkdir -p $ctl/bin
    mv $out/bin/anastroctl $ctl/bin/
  '';

  # `just check` / CI run the test suite; the package build only compiles.
  doCheck = false;

  # crates/api/build.rs embeds the UI, which apid serves at `/` (§15.1).
  env = {
    ANASTRO_UI_DIST = "${web}";
  }
  // lib.optionalAttrs (gitRev != null) { ANASTRO_GIT_SHA = gitRev; };

  passthru = { inherit web; };

  meta = {
    description = "Anastro control plane (anastrod, anastroctl)";
    license = lib.licenses.asl20;
    mainProgram = "anastrod";
  };
}
