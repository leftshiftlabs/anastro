{ pkgs }:

let
  systemd =
    assert pkgs.lib.assertMsg (
      pkgs.systemd.version == "262"
    ) "sysupdate path-swap regression requires pinned systemd 262, got ${pkgs.systemd.version}";
    pkgs.systemd;
  swapOpendir = pkgs.writeText "swap-opendir.c" ''
    #define _GNU_SOURCE
    #include <dirent.h>
    #include <dlfcn.h>
    #include <stdio.h>
    #include <stdlib.h>
    #include <string.h>
    #include <unistd.h>

    DIR *opendir(const char *name) {
      static DIR *(*real_opendir)(const char *);
      static int swapped;
      if (!real_opendir)
        real_opendir = dlsym(RTLD_NEXT, "opendir");
      const char *path = getenv("SWAP_PATH");
      if (!swapped && path && strcmp(name, path) == 0) {
        swapped = 1;
        if (rename(path, getenv("SAVED_PATH")) < 0)
          _exit(90);
        if (rename(getenv("ATTACKER_PATH"), path) < 0)
          _exit(91);
      }
      return real_opendir(name);
    }
  '';
in
pkgs.runCommand "anastro-systemd-262-path-swap"
  {
    nativeBuildInputs = [
      pkgs.coreutils
      pkgs.gcc
      systemd
    ];
  }
  ''
    set -eu
    sysupdate=${systemd}/lib/systemd/systemd-sysupdate
    "$sysupdate" --version | grep -F 'systemd 262'

    work=$TMPDIR/sysupdate-path-swap
    mkdir -p "$work/downloads/source" "$work/attacker" "$work/target-vulnerable" \
      "$work/target-protected" "$work/defs-vulnerable" "$work/defs-protected"
    printf verified > "$work/downloads/source/payload_1.raw"
    printf unverified-replacement > "$work/attacker/payload_1.raw"
    cc -shared -fPIC ${swapOpendir} -ldl -o "$work/swap-opendir.so"

    cat > "$work/defs-vulnerable/10-test.transfer" <<EOF
    [Source]
    Type=regular-file
    Path=/proc/self/fd/0
    MatchPattern=payload_@v.raw

    [Target]
    Type=regular-file
    Path=$work/target-vulnerable
    MatchPattern=payload_@v.raw
    InstancesMax=2
    EOF
    (exec 0< "$work/downloads/source"; \
      SWAP_PATH="$work/downloads/source" \
      SAVED_PATH="$work/downloads/saved" \
      ATTACKER_PATH="$work/attacker" \
      LD_PRELOAD="$work/swap-opendir.so" \
      "$sysupdate" --definitions="$work/defs-vulnerable" update 1)
    test "$(cat "$work/target-vulnerable/payload_1.raw")" = unverified-replacement

    mkdir -m 0700 "$work/private-stage"
    mkdir -m 0700 "$work/private-stage/release"
    cp "$work/downloads/saved/payload_1.raw" "$work/private-stage/release/payload_1.raw"
    test "$(sha256sum "$work/private-stage/release/payload_1.raw" | cut -d' ' -f1)" = \
      1c34f88707b55e6104c4eb20e71ffa3d33e414b71ef689a15fad0640d0ac58cb
    chmod 0400 "$work/private-stage/release/payload_1.raw"
    chmod 0500 "$work/private-stage/release" "$work/private-stage"
    mkdir "$work/attacker"
    printf unverified-replacement > "$work/attacker/payload_1.raw"

    cat > "$work/defs-protected/10-test.transfer" <<EOF
    [Source]
    Type=regular-file
    Path=$work/private-stage/release
    MatchPattern=payload_@v.raw

    [Target]
    Type=regular-file
    Path=$work/target-protected
    MatchPattern=payload_@v.raw
    InstancesMax=2
    EOF
    if SWAP_PATH="$work/private-stage/release" \
      SAVED_PATH="$work/private-stage/saved" \
      ATTACKER_PATH="$work/attacker" \
      LD_PRELOAD="$work/swap-opendir.so" \
      "$sysupdate" --definitions="$work/defs-protected" update 1; then
      echo "post-chase swap unexpectedly succeeded" >&2
      exit 1
    fi
    test ! -e "$work/target-protected/payload_1.raw"
    test "$(cat "$work/private-stage/release/payload_1.raw")" = verified

    "$sysupdate" --definitions="$work/defs-protected" update 1
    test "$(cat "$work/target-protected/payload_1.raw")" = verified
    printf '%s\n' 'systemd 262 post-chase swap: unverified bytes rejected; verified stage installed'
    mkdir "$out"
  ''
