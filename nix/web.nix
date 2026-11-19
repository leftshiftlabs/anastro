# The web UI's build (web/dist), which nix/package.nix embeds in anastrod (§15.1).
{
  lib,
  stdenvNoCC,
  nodejs,
  pnpm_12,
  fetchPnpmDeps,
  pnpmConfigHook,
  # The commit it's built from, which Settings → About shows (web/vite.config.ts).
  gitRev ? null,
}:

let
  fs = lib.fileset;
  pnpm = pnpm_12;
  # What pins its dependencies: the workspace's lockfile and its package.json.
  manifests = fs.unions [
    ../package.json
    ../pnpm-lock.yaml
    ../pnpm-workspace.yaml
    ../web/package.json
  ];
in
stdenvNoCC.mkDerivation (finalAttrs: {
  pname = "anastro-web";
  version = (lib.importTOML ../Cargo.toml).workspace.package.version;

  src = fs.toSource {
    root = ../.;
    fileset = fs.unions [
      manifests
      ../web/index.html
      ../web/tsconfig.json
      ../web/vite.config.ts
      ../web/playwright.config.ts
      ../web/src
      # Chrome's DevTools frontend, copied into the build as it is.
      ../web/public
      ../web/e2e
      # Settings → About shows it (src/routes/preferences.tsx).
      ../web/THIRD_PARTY_NOTICES.md
    ];
  };

  pnpmWorkspaces = [ "@anastro/web" ];
  # Update after changing its dependencies in pnpm-lock.yaml: set it to "", build, and take the hash it reports.
  pnpmDeps = fetchPnpmDeps {
    inherit (finalAttrs) pname version pnpmWorkspaces;
    # Only what pins the dependencies, so a change to the UI fetches nothing.
    src = fs.toSource {
      root = ../.;
      fileset = manifests;
    };
    inherit pnpm;
    fetcherVersion = 5;
    hash = "sha256-YWEtwFzTaGFO1ocOwuDiOr6RX4k9AQ1ui8AoofLNww4=";
  };

  env = lib.optionalAttrs (gitRev != null) { ANASTRO_GIT_SHA = gitRev; };

  nativeBuildInputs = [
    nodejs
    pnpm
    pnpmConfigHook
  ];

  buildPhase = ''
    runHook preBuild
    pnpm --filter @anastro/web build
    runHook postBuild
  '';

  installPhase = ''
    runHook preInstall
    cp -r web/dist $out
    runHook postInstall
  '';
})
