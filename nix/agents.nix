# The anastro-agents sidecar (§14.9): its TypeScript bundled with its
# dependencies into one file (`pnpm build` in agents/), run by the image's
# Node.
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
    ../agents/package.json
  ];
in
stdenvNoCC.mkDerivation (finalAttrs: {
  pname = "anastro-agents";
  version = "0.1.0";

  src = fs.toSource {
    root = ../.;
    fileset = fs.unions [
      manifests
      ../agents/tsconfig.json
      (fs.difference ../agents/src (fs.fileFilter (f: lib.hasSuffix ".test.ts" f.name) ../agents/src))
    ];
  };

  pnpmWorkspaces = [ "@anastro/agents" ];
  # Update after changing its dependencies in pnpm-lock.yaml: set it to "",
  # build, and take the hash it reports. None of them is platform-specific,
  # so one hash serves every architecture.
  pnpmDeps = fetchPnpmDeps {
    inherit (finalAttrs) pname version pnpmWorkspaces;
    # Only what pins the dependencies, so a change to the sources fetches nothing.
    src = fs.toSource {
      root = ../.;
      fileset = manifests;
    };
    inherit pnpm;
    fetcherVersion = 5;
    hash = "sha256-L+RIb/ModnyOJ1WxVek+qYMU/sMLAHKRjhg/JAY1IfQ=";
  };

  nativeBuildInputs = [
    nodejs
    pnpm
    pnpmConfigHook
    makeWrapper
  ];

  buildPhase = ''
    runHook preBuild
    pnpm --filter @anastro/agents build
    runHook postBuild
  '';

  installPhase = ''
    runHook preInstall
    install -Dm644 agents/dist/main.js $out/lib/anastro-agents/main.js
    makeWrapper ${lib.getExe nodejs} $out/bin/anastro-agents \
      --add-flags "$out/lib/anastro-agents/main.js"
    runHook postInstall
  '';

  passthru = { inherit nodejs; };
  meta = {
    description = "Anastro's Pi Durable sidecar";
    license = lib.licenses.asl20;
    mainProgram = "anastro-agents";
  };
})
