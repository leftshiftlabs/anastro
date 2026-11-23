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
  fetchurl,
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
  # Antigravity's own agent (`agy acp`), which Antigravity accounts run through
  # (§17.1): Google's release for each platform, as its updater's manifest
  # (`.../manifests/<target>.json`) names it, pinned to that manifest's SHA-512.
  agyVersion = "1.5.15-5514532022517760";
  agyReleases = {
    aarch64-linux = {
      path = "linux-arm/cli_linux_arm64";
      hash = "sha512-1krXWXgbUN+s+n2YJsCtRplZ0BvfWhcKzUyDRy66McZ3uvAFKsirSO70Dw0/DiYFfnUqq9JDMcefTIgdS4chJQ==";
    };
    x86_64-linux = {
      path = "linux-x64/cli_linux_x64";
      hash = "sha512-rz8L5YuEdZQNefmr6hnnYuzD0mXqn1bP+N2AXie6KZtEowWnlQSn/+br36KaKUxW7cTK7Rh1mQv68v7xUI7IsA==";
    };
    aarch64-darwin = {
      path = "darwin-arm/cli_mac_arm64";
      hash = "sha512-sDqEHrOim+kYpmlgt3X2jtTzvMAvM5YhMbu8JsRuqYPOrGyDKtRu/RHXPZosuX30qyTUvJLuR9PV7Oe42LYSNQ==";
    };
    x86_64-darwin = {
      path = "darwin-x64/cli_mac_x64";
      hash = "sha512-Inbg8YmpF+fqpLAOzln+ahBikURy4TJH9AK1b+JsmvrNCvSUR24xpWEPsLJzQAykAT8nPVbWnG/dfi0OyTP1lg==";
    };
  };
  agyRelease = agyReleases.${stdenv.hostPlatform.system} or null;
  agy = lib.mapNullable (
    r:
    fetchurl {
      url = "https://storage.googleapis.com/antigravity-public/antigravity-cli/${agyVersion}/${r.path}.tar.gz";
      inherit (r) hash;
    }
  ) agyRelease;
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
  ''
  + lib.optionalString (agy != null) ''
    tar -xzf ${agy} -C $out/lib/anastro-agents antigravity
    chmod 0755 $out/lib/anastro-agents/antigravity
  ''
  + ''
    makeWrapper ${lib.getExe nodejs} $out/bin/anastro-agents \
      --add-flags "$out/lib/anastro-agents/main.js" \
      --set ANASTRO_CLAUDE_EXECUTABLE "$out/lib/anastro-agents/claude" \
      --set ANASTRO_ANTIGRAVITY_EXECUTABLE "$out/lib/anastro-agents/antigravity"
    runHook postInstall
  '';

  passthru = { inherit nodejs; };
  meta = {
    description = "Anastro's Pi Durable sidecar";
    license = lib.licenses.asl20;
    mainProgram = "anastro-agents";
  };
})
