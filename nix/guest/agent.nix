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
      ../../third_party/yrs
    ];
  };
  cargoLock = {
    lockFile = ../../Cargo.lock;
    # Cargo.lock's git dependencies, pinned to commits by the crates that
    # take them; a new one needs its hash here (`nix-prefetch-git`).
    outputHashes = {
      "age-0.12.1" = "sha256-CNYGypRocOTPj454fLOr0xGA2zFj54PKPEC6opGE9f4=";
      "crypto-glue-0.2.2" = "sha256-doxb2V82wg+LvrTZb0nlq1FksXCcMPm6Fr6fzIPqf58=";
      "i18n-config-0.4.8" = "sha256-ujGHZLORc4e5lXu7i10jtBKS/Hcipuz3mwZ4+V+pJ9k=";
      "oauth2-5.1.0" = "sha256-v2ABZ678/202yQrZJJ658x2ftsWj7vGyKuLtf5WnLN4=";
      "openidconnect-4.1.0" = "sha256-kb9SXJaw722XHCxDWAQ4a2h132C/KVCpF0E+Hdt+SUM=";
    };
  };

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
