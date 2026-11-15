# The desktop app (desktop/, §15.6) for Linux: its own Cargo workspace, which
# path-depends on crates/anastroctl, against WebKitGTK.
{
  lib,
  callPackage,
  pkg-config,
  wrapGAppsHook3,
  webkitgtk_4_1,
  gtk3,
  libsoup_3,
  librsvg,
  libayatana-appindicator,
}:

let
  fs = lib.fileset;

  crane = (lib.importJSON ../flake.lock).nodes.crane.locked;
  craneLib = callPackage "${
    fetchTarball {
      url = "https://github.com/${crane.owner}/${crane.repo}/archive/${crane.rev}.tar.gz";
      sha256 = crane.narHash;
    }
  }/lib" { };
in
craneLib.buildPackage {
  pname = "anastro-desktop";
  version = (lib.importJSON ../desktop/tauri.conf.json).version;

  src = fs.toSource {
    root = ../.;
    fileset = fs.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../crates
      # anastroctl cluster init writes it out.
      ../examples/single-node
      ../third_party
      ../api/openapi/agents.json
      (fs.difference ../desktop (fs.maybeMissing ../desktop/target))
    ];
  };
  cargoToml = ../desktop/Cargo.toml;
  cargoLock = ../desktop/Cargo.lock;
  postUnpack = ''
    cd $sourceRoot/desktop
    sourceRoot=.
  '';
  # Third-party and path crates in one build: crane's stubbed-out dependency
  # pass doesn't reach a path dependency's own workspace.
  cargoArtifacts = null;
  cargoExtraArgs = "--locked";
  strictDeps = true;
  doCheck = false;

  nativeBuildInputs = [
    pkg-config
    wrapGAppsHook3
  ];
  buildInputs = [
    webkitgtk_4_1
    gtk3
    libsoup_3
    librsvg
  ];

  # The tray loads libayatana-appindicator at run time.
  preFixup = ''
    gappsWrapperArgs+=(--prefix LD_LIBRARY_PATH : ${lib.makeLibraryPath [ libayatana-appindicator ]})
  '';

  postInstall = ''
    # The crate's static and shared libraries are for iOS (desktop/Cargo.toml).
    rm -rf $out/lib
    mv $out/bin/anastro-desktop $out/bin/anastro
    install -Dm644 icons/128x128@2x.png $out/share/icons/hicolor/256x256/apps/com.leftshift.anastro.png
    install -Dm644 icons/128x128.png $out/share/icons/hicolor/128x128/apps/com.leftshift.anastro.png
    install -Dm644 /dev/stdin $out/share/applications/com.leftshift.anastro.desktop <<EOF
    [Desktop Entry]
    Type=Application
    Name=Anastro
    Comment=Coding agents on hardware you own
    Exec=anastro %u
    Icon=com.leftshift.anastro
    Categories=Development;
    MimeType=x-scheme-handler/anastro;
    StartupWMClass=anastro
    EOF
  '';

  meta = {
    description = "Anastro's desktop app";
    license = lib.licenses.asl20;
    mainProgram = "anastro";
    platforms = lib.platforms.linux;
  };
}
