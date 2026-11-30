{
  lib,
  callPackage,
  makeWrapper,
  openssl,
  gitRev ? null,
  web ? callPackage ./web.nix { inherit gitRev; },
}:

let
  fs = lib.fileset;

  # crane at flake.lock's pin, fetched here so that every caller (the NixOS
  # module's default, the VM tests, the dev clusters) needs no flake input.
  crane = (lib.importJSON ../flake.lock).nodes.crane.locked;
  craneLib = callPackage "${
    fetchTarball {
      url = "https://github.com/${crane.owner}/${crane.repo}/archive/${crane.rev}.tar.gz";
      sha256 = crane.narHash;
    }
  }/lib" { };

  common = {
    pname = "anastro";
    version = (lib.importTOML ../Cargo.toml).workspace.package.version;

    src = fs.toSource {
      root = ../.;
      fileset = fs.unions [
        ../Cargo.toml
        ../Cargo.lock
        ../crates
        # anastroctl cluster init writes it out.
        ../examples/single-node
        # anastroctl checks project release manifests against it.
        ../nix/release/secureboot-public/db.crt
        ../third_party/yrs
        # The agents client is generated from it at build time (§14.9).
        ../api/openapi/agents.json
      ];
    };
    strictDeps = true;

    # anastrod for nodes; anastroctl, for operators, on its own.
    cargoExtraArgs = "--locked -p anastrod -p anastroctl";

    # `just check` / CI run the test suite; the package build only compiles.
    doCheck = false;
  };

  # The crates Cargo.lock pins, vendored from the real sources: from the
  # stubbed ones (cargoArtifacts' dummySrc), crane would have to build those
  # while evaluating, on a builder of the target's system.
  cargoVendorDir = craneLib.vendorCargoDeps { inherit (common) src; };

  # The third-party crates alone, built from Cargo.lock with the workspace's
  # own sources stubbed out: a derivation of their own, so an edit to the
  # workspace rebuilds only its crates, and a change to the web UI none.
  # crates/netwatch and third_party/yrs are patched dependencies (Cargo.toml's
  # [patch]), not ours: they stay real.
  cargoArtifacts = craneLib.buildDepsOnly (
    common
    // {
      inherit cargoVendorDir;
      # Only what the build reuses: no `cargo check` pass of its own.
      cargoCheckCommand = "true";
      dummySrc = craneLib.mkDummySrc {
        inherit (common) src;
        extraDummyScript = ''
          rm -rf $out/crates/netwatch
          cp -r ${
            fs.toSource {
              root = ../crates/netwatch;
              fileset = ../crates/netwatch;
            }
          } $out/crates/netwatch
          rm -rf $out/third_party/yrs
          cp -r ${
            fs.toSource {
              root = ../third_party/yrs;
              fileset = ../third_party/yrs;
            }
          } $out/third_party/yrs
        '';
      };
    }
  );
in
craneLib.buildPackage (
  common
  // {
    inherit cargoArtifacts cargoVendorDir;

    outputs = [
      "out"
      "ctl"
    ];
    nativeBuildInputs = [ makeWrapper ];
    postInstall = ''
      mkdir -p $ctl/bin
      mv $out/bin/anastroctl $ctl/bin/
      wrapProgram $ctl/bin/anastroctl --prefix PATH : ${lib.makeBinPath [ openssl ]}
    '';

    # crates/api/build.rs embeds the UI, which apid serves at `/` (§15.1).
    env = {
      ANASTRO_UI_DIST = "${web}";
    }
    // lib.optionalAttrs (gitRev != null) { ANASTRO_GIT_SHA = gitRev; };

    passthru = { inherit web cargoArtifacts; };

    meta = {
      description = "Anastro control plane (anastrod, anastroctl)";
      license = lib.licenses.asl20;
      mainProgram = "anastrod";
    };
  }
)
