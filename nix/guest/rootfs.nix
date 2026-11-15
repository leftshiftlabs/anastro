# The guest image's root: an erofs image of a few packages' closure, with
# `/usr/bin` linking their binaries and anastro-guest as init: the tools an
# agent reaches for without asking (Python and uv, Node, a C toolchain,
# ripgrep, jq and the like), nix-ld for binaries built for other Linuxes, and
# the image's own nixpkgs, so `nix shell nixpkgs#…` fetches no nixpkgs first.
# Read-only:
# init lays a writable overlay over it (crates/guest/src/init.rs), whose
# upper layer is on the machine's disk, so what Nix adds to /nix stays there.
{
  lib,
  runCommand,
  buildEnv,
  closureInfo,
  writeText,
  erofs-utils,
  agent,
  bashInteractive,
  cacert,
  dejavu_fonts,
  liberation_ttf,
  makeFontsConf,
  noto-fonts-color-emoji,
  playwright-driver,
  coreutils,
  curl,
  diffutils,
  e2fsprogs,
  findutils,
  gawk,
  gitMinimal,
  gh,
  writeShellScriptBin,
  writeShellScript,
  gnugrep,
  gnused,
  gnutar,
  gzip,
  less,
  ncurses,
  nix,
  procps,
  which,
  sqlite,
  xz,
  stdenv,
  path,
  nix-ld,
  python3,
  uv,
  nodejs,
  gcc,
  gnumake,
  pkg-config,
  ripgrep,
  fd,
  jq,
  tree,
  file,
  gnupatch,
  zip,
  unzip,
  bzip2,
  zstd,
  wget,
  rsync,
  lsof,
  iproute2,
  netcat-openbsd,
  dnsutils,
  openssh,
  git-lfs,
  tmux,
  vim,
  nano,
  zlib,
  openssl,
  attr,
  acl,
  libssh,
  libxml2,
  libsodium,
  util-linux,
  libffi,
  expat,
  # What a Nix environment adds (§14.2): each package's `bin` joins `/usr/bin`.
  extraPackages ? [ ],
  firmware ? [ ],
}:

let
  # The machine's browser (§15.3), which the guest agent runs: Chromium's
  # headless shell, a third of the full browser's size.
  browser =
    let
      browsers = playwright-driver.browsers.override {
        withChromium = false;
        withChromiumHeadlessShell = true;
        withFirefox = false;
        withWebkit = false;
        withFfmpeg = false;
      };
    in
    runCommand "anastro-browser" { } ''
      mkdir -p $out/bin
      ln -s ${browsers}/chromium_headless_shell-*/chrome-headless-shell-*/chrome-headless-shell $out/bin/
      test -x $out/bin/chrome-headless-shell
    '';
  # What it renders text with: fontconfig reads /etc/fonts (the guest agent
  # sets FONTCONFIG_FILE to it).
  fontsConfBase = makeFontsConf {
    fontDirectories = [
      dejavu_fonts
      liberation_ttf
      noto-fonts-color-emoji
    ];
  };
  # The browser reads fonts with a fontconfig of its own, whose cache only it
  # writes: made here by starting it once, so a machine's first start doesn't
  # spend seconds building it.
  fontCache = runCommand "anastro-browser-font-cache" { } ''
    mkdir -p $out
    cat > fonts.conf <<EOF
    <?xml version="1.0"?>
    <!DOCTYPE fontconfig SYSTEM "urn:fontconfig:fonts.dtd">
    <fontconfig>
      <cachedir>$out</cachedir>
      <include>${fontsConfBase}</include>
    </fontconfig>
    EOF
    export HOME=$TMPDIR FONTCONFIG_FILE=$PWD/fonts.conf
    ${browser}/bin/chrome-headless-shell --no-sandbox --disable-gpu --disable-dev-shm-usage \
      --remote-debugging-port=0 --user-data-dir=$TMPDIR/profile about:blank >/dev/null 2>&1 &
    for _ in $(seq 600); do
      [ -s $TMPDIR/profile/DevToolsActivePort ] && break
      sleep 0.2
    done
    kill $! || true
    wait || true
    ls $out/*.cache-*
  '';
  fontsConf = writeText "fonts.conf" ''
    <?xml version="1.0"?>
    <!DOCTYPE fontconfig SYSTEM "urn:fontconfig:fonts.dtd">
    <fontconfig>
      <cachedir>${fontCache}</cachedir>
      <include>${fontsConfBase}</include>
    </fontconfig>
  '';
  # Binaries built for other Linuxes (a prebuilt wheel's or npm package's, uv's
  # Python, an installer's) ask for the usual loader: nix-ld, which runs them
  # with the image's glibc and these libraries (NixOS's nix-ld defaults, but
  # systemd), named by NIX_LD and NIX_LD_LIBRARY_PATH (crates/guest/src/agent.rs).
  nixLdLibs = buildEnv {
    name = "anastro-nix-ld-libs";
    paths = map lib.getLib [
      stdenv.cc.cc
      zlib
      zstd
      bzip2
      xz
      openssl
      curl
      attr
      acl
      libssh
      libxml2
      libsodium
      util-linux
      libffi
      expat
      ncurses
    ];
    pathsToLink = [ "/lib" ];
    ignoreCollisions = true;
  };
  fhsLoader =
    if stdenv.hostPlatform.isx86_64 then
      "lib64/ld-linux-x86-64.so.2"
    else if stdenv.hostPlatform.isAarch64 then
      "lib/ld-linux-aarch64.so.1"
    else
      throw "no FHS loader path for ${stdenv.hostPlatform.system}";
  # The image's nixpkgs, which the registry names `nixpkgs` (nixConf).
  nixpkgsSrc = builtins.path {
    name = "source";
    inherit path;
  };
  # Locked by its NAR hash, so Nix takes the path as it is in the store
  # rather than copying it there again for every evaluation.
  registry =
    runCommand "registry.json"
      {
        nativeBuildInputs = [
          nix
          jq
        ];
      }
      ''
        jq -n --arg path ${nixpkgsSrc} --arg narHash "$(nix-hash --type sha256 --sri ${nixpkgsSrc})" '{
          version: 2,
          flakes: [{
            from: { type: "indirect", id: "nixpkgs" },
            to: { type: "path", path: $path, narHash: $narHash }
          }]
        }' > $out
      '';
  # No pip outside a virtualenv: it would write into the store.
  pipHint = writeShellScriptBin "pip" ''
    echo "pip: not installed system-wide. Use uv: uv venv && uv pip install <pkg>, or uv run --with <pkg> <cmd>." >&2
    exit 1
  '';
  env = buildEnv {
    name = "anastro-guest-env";
    paths = [
      agent
      bashInteractive
      browser
      coreutils
      curl
      diffutils
      # mkfs.ext4 for the machine's disk on its first boot.
      e2fsprogs
      findutils
      gawk
      gitMinimal
      (writeShellScriptBin "gh" ''
        exec ${agent}/bin/git-credential-anastro gh ${gh}/bin/gh "$@"
      '')
      gnugrep
      gnused
      gnutar
      gzip
      less
      # clear, tput and reset, and the terminfo the terminal's TERM names.
      ncurses
      # Single-user, as root: builds run in the machine (§14.2).
      nix
      procps
      which
      xz
      # mount, umount, lsblk, findmnt and the like; after coreutils and procps,
      # whose kill and the rest win a collision.
      (lib.getBin util-linux)
      # What an agent reaches for: languages, a toolchain, search, archives,
      # network and debugging tools, editors.
      python3
      uv
      pipHint
      (writeShellScriptBin "pip3" ''exec ${pipHint}/bin/pip "$@"'')
      nodejs
      gcc
      gnumake
      pkg-config
      ripgrep
      fd
      jq
      tree
      file
      gnupatch
      zip
      unzip
      bzip2
      zstd
      wget
      rsync
      (lib.getBin sqlite)
      lsof
      iproute2
      netcat-openbsd
      dnsutils
      openssh
      git-lfs
      tmux
      vim
      nano
    ]
    ++ extraPackages;
    pathsToLink = [
      "/bin"
      "/share/terminfo"
    ];
    ignoreCollisions = true;
  };
  gitHook = writeShellScript "anastro-git-hook" (
    builtins.replaceStrings [ "@helper@" ] [ "${agent}/bin/git-credential-anastro" ] (
      builtins.readFile ../../crates/guest/src/git-hook.sh
    )
  );
  gitHooks = runCommand "anastro-git-hooks" { } ''
    mkdir -p $out
    for hook in applypatch-msg pre-applypatch post-applypatch pre-commit pre-merge-commit \
      prepare-commit-msg commit-msg post-commit pre-rebase post-checkout post-merge pre-push \
      pre-receive update proc-receive post-receive post-update reference-transaction \
      push-to-checkout pre-auto-gc post-rewrite sendemail-validate fsmonitor-watchman \
      p4-changelist p4-prepare-changelist p4-post-changelist post-index-change; do
      ln -s ${gitHook} "$out/$hook"
    done
  '';
  closure = closureInfo {
    rootPaths = [
      env
      cacert
      fontsConf
      gitHooks
      nixLdLibs
      nix-ld
      nixpkgsSrc
      registry
    ]
    ++ firmware;
  };
  # Git asks the host agent for credentials, per repository (§19.3).
  gitconfig = writeText "gitconfig" ''
    [alias]
      anastro-branch = !git-credential-anastro branch
      anastro-commit = !git-credential-anastro commit
    [core]
      hooksPath = /etc/anastro/git-hooks
    [url "http://127.0.0.1:7446/v1/git/"]
      pushInsteadOf = https://github.com/
    [credential "https://github.com"]
    	helper = anastro
    	useHttpPath = true
  '';
  # Root's own store, no daemon or build users. The kernel has the namespaces
  # the sandbox needs; builds are under /nix/var/nix/builds, on the disk.
  nixConf = writeText "nix.conf" ''
    experimental-features = nix-command flakes
    substituters = https://cache.nixos.org
    trusted-public-keys = cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=
    build-users-group =
    sandbox = true
    max-jobs = auto
    cores = 0
    ssl-cert-file = /etc/ssl/certs/ca-certificates.crt
    nix-path = nixpkgs=flake:nixpkgs
    flake-registry =
  '';
  # The agent's environment (crates/guest/src/agent.rs) has these already;
  # this is for a login shell started without it.
  profile = writeText "profile" ''
    PS1='\u@\h:\w\$ '
    export GIT_CONFIG_SYSTEM=/etc/gitconfig
    export NIX_SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt
    export NIX_LD=/usr/lib/nix-ld/ld.so NIX_LD_LIBRARY_PATH=/usr/lib/nix-ld/lib
    export UV_PYTHON_PREFERENCE=only-managed
    case ":$PATH:" in
      *:/nix/var/nix/profiles/default/bin:*) ;;
      *) export PATH="$HOME/.local/bin:$HOME/.nix-profile/bin:/nix/var/nix/profiles/default/bin:$PATH" ;;
    esac
    for f in /etc/profile.d/*.sh; do
      [ -r "$f" ] && . "$f"
    done
    unset f
  '';
in
runCommand "anastro-guest-rootfs.img"
  {
    nativeBuildInputs = [
      erofs-utils
      nix
    ];
    passthru = { inherit env; };
    # The image holds its closure: what it names isn't needed beside it.
    __structuredAttrs = true;
    unsafeDiscardReferences.out = true;
  }
  ''
    root=$PWD/root
    mkdir -p $root/nix/store $root/usr/share $root/etc/ssl/certs $root/etc/profile.d \
      $root/proc $root/sys $root/dev $root/run $root/tmp $root/root $root/home \
      $root/var/tmp $root/mnt $root/workspace $root/.anastro/rw $root/.anastro/root $root/.anastro/old \
      $root/etc/nix $root/etc/fonts $root/nix/var/nix/gcroots
    xargs -a ${closure}/store-paths cp -a -t $root/nix/store
    # Nix knows the image's paths as valid, and keeps them from its GC.
    HOME=$TMPDIR NIX_REMOTE="local?root=$root" nix-store --load-db < ${closure}/registration
    ${lib.getBin sqlite}/bin/sqlite3 $root/nix/var/nix/db/db.sqlite 'UPDATE ValidPaths SET registrationTime = 1'
    # For init to register them again where the disk's database lacks them.
    cp ${closure}/registration $root/etc/nix/registration
    ln -s ${env} $root/nix/var/nix/gcroots/anastro-guest-env
    ln -s ${cacert} $root/nix/var/nix/gcroots/cacert
    ln -s ${nixLdLibs} $root/nix/var/nix/gcroots/nix-ld-libs
    ln -s ${nix-ld} $root/nix/var/nix/gcroots/nix-ld
    ln -s ${nixpkgsSrc} $root/nix/var/nix/gcroots/nixpkgs
    mkdir -p $root/usr/lib/nix-ld $root/$(dirname ${fhsLoader})
    ln -s ${stdenv.cc.bintools.dynamicLinker} $root/usr/lib/nix-ld/ld.so
    ln -s ${nixLdLibs}/lib $root/usr/lib/nix-ld/lib
    ln -s ${nix-ld}/libexec/nix-ld $root/${fhsLoader}
    ln -s ${env}/bin $root/usr/bin
    ln -s ${env}/share/terminfo $root/usr/share/terminfo
    ln -s usr/bin $root/bin
    ln -s usr/bin $root/sbin
    ln -s ${cacert}/etc/ssl/certs/ca-bundle.crt $root/etc/ssl/certs/ca-certificates.crt
    mkdir -p $root/lib/firmware
    ${lib.concatMapStringsSep "\n" (fw: "cp -a ${fw}/lib/firmware/. $root/lib/firmware/") firmware}
    cp ${profile} $root/etc/profile
    cp ${gitconfig} $root/etc/gitconfig
    mkdir -p $root/etc/anastro
    ln -s ${gitHooks} $root/etc/anastro/git-hooks
    cp ${nixConf} $root/etc/nix/nix.conf
    cp ${registry} $root/etc/nix/registry.json
    ln -s ${fontsConf} $root/etc/fonts/fonts.conf
    printf 'root:x:0:0:root:/root:/bin/bash\nnobody:x:65534:65534:nobody:/var/empty:/bin/false\n' > $root/etc/passwd
    printf 'root:x:0:\ntty:x:5:\nnogroup:x:65534:\n' > $root/etc/group
    printf 'ID=anastro-guest\nNAME="Anastro guest"\n' > $root/etc/os-release
    printf '127.0.0.1 localhost\n::1 localhost\n' > $root/etc/hosts
    chmod 1777 $root/tmp $root/var/tmp
    chmod 0700 $root/root
    mkfs.erofs -zlz4hc,12 --all-root -T0 -Uclear $out $root
  ''
