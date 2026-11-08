# The anastro-agents sidecar (§14.9): its TypeScript sources and production
# dependencies, run by the Bun the image pins. No build step: Bun runs the
# sources as they are.
{
  lib,
  stdenvNoCC,
  bun,
  makeWrapper,
}:

let
  fs = lib.fileset;
  src = fs.toSource {
    root = ../agents;
    fileset = fs.unions [
      ../agents/package.json
      ../agents/bun.lock
      ../agents/tsconfig.json
      (fs.difference ../agents/src (fs.fileFilter (f: lib.hasSuffix ".test.ts" f.name) ../agents/src))
    ];
  };

  # The production dependencies, as `bun install` lays them out from the
  # lockfile. None of them is platform-specific, so one hash serves both
  # architectures; update it when bun.lock changes.
  nodeModules = stdenvNoCC.mkDerivation {
    pname = "anastro-agents-node-modules";
    version = "0.1.0";
    src = fs.toSource {
      root = ../agents;
      fileset = fs.unions [
        ../agents/package.json
        ../agents/bun.lock
      ];
    };
    nativeBuildInputs = [ bun ];
    dontConfigure = true;
    buildPhase = ''
      export HOME=$TMPDIR
      bun install --frozen-lockfile --production --ignore-scripts --no-progress
    '';
    installPhase = ''
      mkdir -p $out
      cp -R node_modules $out/
    '';
    dontFixup = true;
    outputHashMode = "recursive";
    outputHashAlgo = "sha256";
    outputHash = "sha256-PA9PgfXDFlQf27XWYgx5NnbHNpwgiPjSXqaFibMeDmU=";
  };
in
stdenvNoCC.mkDerivation {
  pname = "anastro-agents";
  version = "0.1.0";
  inherit src;
  nativeBuildInputs = [ makeWrapper ];
  dontConfigure = true;
  dontBuild = true;
  installPhase = ''
    mkdir -p $out/lib/anastro-agents $out/bin
    cp -R package.json src $out/lib/anastro-agents/
    ln -s ${nodeModules}/node_modules $out/lib/anastro-agents/node_modules
    makeWrapper ${lib.getExe bun} $out/bin/anastro-agents \
      --add-flags "$out/lib/anastro-agents/src/main.ts"
  '';
  passthru = { inherit nodeModules bun; };
  meta = {
    description = "Anastro's Pi Durable sidecar";
    license = lib.licenses.asl20;
    mainProgram = "anastro-agents";
  };
}
