# anastro-op-sdk (§19.4): opd's helper running 1Password's JavaScript SDK,
# bundled into one file (`pnpm build` in op-sdk/) beside the SDK core's
# WebAssembly, run by the image's Node.
{
  lib,
  stdenvNoCC,
  nodejs,
  pnpm_12,
  fetchPnpmDeps,
  pnpmConfigHook,
  makeWrapper,
}:

let
  fs = lib.fileset;
  pnpm = pnpm_12;
  # What pins its dependencies: the workspace's lockfile and its package.json.
  manifests = fs.unions [
    ../package.json
    ../pnpm-lock.yaml
    ../pnpm-workspace.yaml
    ../op-sdk/package.json
  ];
in
stdenvNoCC.mkDerivation (finalAttrs: {
  pname = "anastro-op-sdk";
  version = "0.1.0";

  src = fs.toSource {
    root = ../.;
    fileset = fs.unions [
      manifests
      ../op-sdk/build.mjs
      ../op-sdk/tsconfig.json
      (fs.difference ../op-sdk/src (fs.fileFilter (f: lib.hasSuffix ".test.ts" f.name) ../op-sdk/src))
    ];
  };

  pnpmWorkspaces = [ "@anastro/op-sdk" ];
  # Update after changing its dependencies in pnpm-lock.yaml: set it to "",
  # build, and take the hash it reports. The SDK is JavaScript and
  # WebAssembly, so one hash serves every architecture.
  pnpmDeps = fetchPnpmDeps {
    inherit (finalAttrs) pname version pnpmWorkspaces;
    src = fs.toSource {
      root = ../.;
      fileset = manifests;
    };
    inherit pnpm;
    fetcherVersion = 5;
    hash = "sha256-ODVnw1DADAZnw6PmLhc4kIAWeykQ6tXojD82CL7bg1Q=";
  };

  nativeBuildInputs = [
    nodejs
    pnpm
    pnpmConfigHook
    makeWrapper
  ];

  buildPhase = ''
    runHook preBuild
    pnpm --filter @anastro/op-sdk build
    runHook postBuild
  '';

  installPhase = ''
    runHook preInstall
    install -Dm644 op-sdk/dist/main.cjs $out/lib/anastro-op-sdk/main.cjs
    install -Dm644 op-sdk/dist/core_bg.wasm $out/lib/anastro-op-sdk/core_bg.wasm
    makeWrapper ${lib.getExe nodejs} $out/bin/anastro-op-sdk \
      --add-flags "$out/lib/anastro-op-sdk/main.cjs"
    runHook postInstall
  '';

  meta = {
    description = "Anastro's 1Password SDK helper for opd";
    license = lib.licenses.asl20;
    mainProgram = "anastro-op-sdk";
  };
})
