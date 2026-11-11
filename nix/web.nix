# The web UI's build (web/dist), which nix/package.nix embeds in anastrod (§15.1).
{
  lib,
  stdenvNoCC,
  nodejs,
  pnpm_12,
  fetchPnpmDeps,
  pnpmConfigHook,
}:

let
  fs = lib.fileset;
  pnpm = pnpm_12;
in
stdenvNoCC.mkDerivation (finalAttrs: {
  pname = "anastro-web";
  version = (lib.importTOML ../Cargo.toml).workspace.package.version;

  src = fs.toSource {
    root = ../web;
    fileset = fs.unions [
      ../web/index.html
      ../web/package.json
      ../web/pnpm-lock.yaml
      ../web/pnpm-workspace.yaml
      ../web/tsconfig.json
      ../web/vite.config.ts
      ../web/playwright.config.ts
      ../web/src
      ../web/e2e
      # Settings → About shows it (src/routes/preferences.tsx).
      ../web/THIRD_PARTY_NOTICES.md
    ];
  };

  # Update after changing web/pnpm-lock.yaml: set it to "", build, and take the hash it reports.
  pnpmDeps = fetchPnpmDeps {
    inherit (finalAttrs) pname version;
    # Only what pins the dependencies, so a change to the UI fetches nothing.
    src = fs.toSource {
      root = ../web;
      fileset = fs.unions [
        ../web/package.json
        ../web/pnpm-lock.yaml
        ../web/pnpm-workspace.yaml
      ];
    };
    inherit pnpm;
    fetcherVersion = 5;
    hash = "sha256-5p1F/g0qSJRL3dbXuh9y5z4NLlhNr2z5gMowJarqEHc=";
  };

  nativeBuildInputs = [
    nodejs
    pnpm
    pnpmConfigHook
  ];

  buildPhase = ''
    runHook preBuild
    pnpm build
    runHook postBuild
  '';

  installPhase = ''
    runHook preInstall
    cp -r dist $out
    runHook postInstall
  '';
})
