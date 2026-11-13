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
  autoPatchelfHook,
  stdenv,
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
  # Stripping Bun's embedded executable would remove Claude Code's payload.
  dontStrip = true;

  src = fs.toSource {
    root = ../.;
    fileset = fs.unions [
      manifests
      ../agents/build.mjs
      ../agents/tsconfig.json
      (fs.difference ../agents/src (fs.fileFilter (f: lib.hasSuffix ".test.ts" f.name) ../agents/src))
    ];
  };

  pnpmWorkspaces = [ "@anastro/agents" ];
  # Update after changing its dependencies in pnpm-lock.yaml: set it to "",
  # build, and take the hash it reports. The fetcher includes optional binaries
  # for every platform, so one hash serves every architecture.
  pnpmDeps = fetchPnpmDeps {
    inherit (finalAttrs) pname version pnpmWorkspaces;
    # Only what pins the dependencies, so a change to the sources fetches nothing.
    src = fs.toSource {
      root = ../.;
      fileset = manifests;
    };
    inherit pnpm;
    fetcherVersion = 5;
    hash = "sha256-JaA4Lqcr6XwOsR6V9QzPAsWCtQFt+SIpKD19KbjFT7Y=";
  };

  nativeBuildInputs = [
    nodejs
    pnpm
    pnpmConfigHook
    makeWrapper
  ]
  ++ lib.optionals stdenv.hostPlatform.isLinux [ autoPatchelfHook ];

  buildInputs = lib.optionals stdenv.hostPlatform.isLinux [ stdenv.cc.cc.lib ];

  buildPhase = ''
    runHook preBuild
    pnpm --filter @anastro/agents build
    runHook postBuild
  '';

  installPhase = ''
    runHook preInstall
    install -Dm644 agents/dist/main.js $out/lib/anastro-agents/main.js
    install -Dm755 agents/dist/claude $out/lib/anastro-agents/claude
    makeWrapper ${lib.getExe nodejs} $out/bin/anastro-agents \
      --add-flags "$out/lib/anastro-agents/main.js" \
      --set ANASTRO_CLAUDE_EXECUTABLE "$out/lib/anastro-agents/claude"
    runHook postInstall
  '';

  passthru = { inherit nodejs; };
  meta = {
    description = "Anastro's Pi Durable sidecar";
    license = lib.licenses.asl20;
    mainProgram = "anastro-agents";
  };
})
