# The guest image's root: an erofs image of a few packages' closure, with
# `/usr/bin` linking their binaries and anastro-guest as init. Read-only:
# init lays a writable overlay over it (crates/guest/src/init.rs).
{
  runCommand,
  buildEnv,
  closureInfo,
  writeText,
  erofs-utils,
  agent,
  bashInteractive,
  cacert,
  coreutils,
  curl,
  diffutils,
  e2fsprogs,
  findutils,
  gawk,
  gitMinimal,
  gnugrep,
  gnused,
  gnutar,
  gzip,
  less,
  ncurses,
  procps,
  which,
  xz,
  # What a Nix environment adds (§14.2): each package's `bin` joins `/usr/bin`.
  extraPackages ? [ ],
}:

let
  env = buildEnv {
    name = "anastro-guest-env";
    paths = [
      agent
      bashInteractive
      coreutils
      curl
      diffutils
      # mkfs.ext4 for the machine's disk on its first boot.
      e2fsprogs
      findutils
      gawk
      gitMinimal
      gnugrep
      gnused
      gnutar
      gzip
      less
      # clear, tput and reset, and the terminfo the terminal's TERM names.
      ncurses
      procps
      which
      xz
    ]
    ++ extraPackages;
    pathsToLink = [
      "/bin"
      "/share/terminfo"
    ];
    ignoreCollisions = true;
  };
  closure = closureInfo {
    rootPaths = [
      env
      cacert
    ];
  };
  # Git asks the host agent for credentials, per repository (§19.3).
  gitconfig = writeText "gitconfig" ''
    [credential "https://github.com"]
    	helper = anastro
    	useHttpPath = true
  '';
  profile = writeText "profile" ''
    PS1='\u@\h:\w\$ '
    export GIT_CONFIG_SYSTEM=/etc/gitconfig
    for f in /etc/profile.d/*.sh; do
      [ -r "$f" ] && . "$f"
    done
    unset f
  '';
in
runCommand "anastro-guest-rootfs.img"
  {
    nativeBuildInputs = [ erofs-utils ];
    passthru = { inherit env; };
    # The image holds its closure: what it names isn't needed beside it.
    __structuredAttrs = true;
    unsafeDiscardReferences.out = true;
  }
  ''
    root=$PWD/root
    mkdir -p $root/nix/store $root/usr/share $root/etc/ssl/certs $root/etc/profile.d \
      $root/proc $root/sys $root/dev $root/run $root/tmp $root/root $root/home \
      $root/var/tmp $root/mnt $root/workspace $root/.anastro/rw $root/.anastro/root $root/.anastro/old
    xargs -a ${closure}/store-paths cp -a -t $root/nix/store
    ln -s ${env}/bin $root/usr/bin
    ln -s ${env}/share/terminfo $root/usr/share/terminfo
    ln -s usr/bin $root/bin
    ln -s usr/bin $root/sbin
    ln -s ${cacert}/etc/ssl/certs/ca-bundle.crt $root/etc/ssl/certs/ca-certificates.crt
    cp ${profile} $root/etc/profile
    cp ${gitconfig} $root/etc/gitconfig
    printf 'root:x:0:0:root:/root:/bin/bash\nnobody:x:65534:65534:nobody:/var/empty:/bin/false\n' > $root/etc/passwd
    printf 'root:x:0:\ntty:x:5:\nnogroup:x:65534:\n' > $root/etc/group
    printf 'ID=anastro-guest\nNAME="Anastro guest"\n' > $root/etc/os-release
    printf '127.0.0.1 localhost\n::1 localhost\n' > $root/etc/hosts
    chmod 1777 $root/tmp $root/var/tmp
    chmod 0700 $root/root
    mkfs.erofs -zlz4hc,12 --all-root -T0 -Uclear $out $root
  ''
