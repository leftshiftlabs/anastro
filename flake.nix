{
  description = "Anastro";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
    # nix/package.nix builds with it, reading its pin from flake.lock.
    crane.url = "github:ipetkov/crane";
  };

  outputs =
    {
      self,
      nixpkgs,
      flake-utils,
      ...
    }:
    {
      nixosModules.default = ./nix/modules/anastro.nix;
      darwinModules.worker = ./nix/macos/worker.nix;

      # A guest environment for machines (§14.2), for a flake of your own:
      #   packages.aarch64-linux.python = anastro.lib.guestEnvironment {
      #     system = "aarch64-linux"; packages = pkgs: [ pkgs.python3 ];
      #   };
      lib.guestEnvironment =
        {
          system,
          name ? "anastro-guest-env",
          packages ? (_: [ ]),
          guestKernel ? null,
          firmware ? (_: [ ]),
        }:
        let
          pkgs = nixpkgs.legacyPackages.${system};
        in
        (import ./nix/guest { inherit pkgs; }).environment (
          {
            inherit name;
            packages = packages pkgs;
            firmware = firmware pkgs;
          }
          // nixpkgs.lib.optionalAttrs (guestKernel != null) { inherit guestKernel; }
        );

      # The node image as it ships (§3.1), per architecture:
      # .#nixosConfigurations.node-<arch>.config.system.build.{image,installer,iso,release}.
      # Signed for the project's Secure Boot keys unless a build sets its own.
      nixosConfigurations = nixpkgs.lib.genAttrs' [ "aarch64-linux" "x86_64-linux" ] (
        system:
        nixpkgs.lib.nameValuePair "node-${nixpkgs.lib.head (nixpkgs.lib.splitString "-" system)}" (
          nixpkgs.lib.nixosSystem {
            inherit system;
            modules = [
              ./nix/modules/anastro.nix
              ./nix/modules/image.nix
              {
                anastro.image.generation = nixpkgs.lib.mkDefault 1;
                anastro.image.secureBoot.publicKeys = nixpkgs.lib.mkDefault ./nix/release/secureboot-public;
                services.anastro.enable = true;
                networking.hostName = "";
                system.stateVersion = "25.11";
              }
            ]
            # A dev image with Bazel's binaries (`just iso`, nix/prebuilt.nix):
            # ANASTRO_PREBUILT names their directory, read with --impure. A
            # pure evaluation sees it empty and builds nix/package.nix.
            ++ nixpkgs.lib.optional (builtins.getEnv "ANASTRO_PREBUILT" != "") (
              { pkgs, ... }:
              {
                services.anastro.package = pkgs.callPackage ./nix/prebuilt.nix {
                  dir = /. + builtins.getEnv "ANASTRO_PREBUILT";
                };
              }
            );
          }
        )
      )
      // nixpkgs.lib.genAttrs' [ "aarch64-linux" "x86_64-linux" ] (
        system:
        nixpkgs.lib.nameValuePair "dev-node-${nixpkgs.lib.head (nixpkgs.lib.splitString "-" system)}" (
          nixpkgs.lib.nixosSystem {
            inherit system;
            modules = [
              ./nix/modules/anastro.nix
              ./nix/modules/image.nix
              {
                anastro.image.development = true;
                anastro.image.generation = nixpkgs.lib.mkDefault 1;
                services.anastro.enable = true;
                networking.hostName = "";
                system.stateVersion = "25.11";
              }
            ]
            ++ nixpkgs.lib.optional (builtins.getEnv "ANASTRO_PREBUILT" != "") (
              { pkgs, ... }:
              {
                services.anastro.package = pkgs.callPackage ./nix/prebuilt.nix {
                  dir = /. + builtins.getEnv "ANASTRO_PREBUILT";
                };
              }
            );
          }
        )
      );
    }
    // flake-utils.lib.eachDefaultSystem (
      system:
      let
        pkgs = nixpkgs.legacyPackages.${system};
        inherit (pkgs) lib;
        postgresql = pkgs.postgresql_17;

        vmTests = import ./nix/tests { inherit pkgs; };
        vmChecks = lib.mapAttrs' (n: t: lib.nameValuePair "vm-${n}" t) vmTests;
        portableChecks = {
          macos-guest-security = pkgs.callPackage ./nix/tests/macos-guest-security.nix { };
        };
        linuxChecks = vmChecks // portableChecks // {
          secureboot-release-input = pkgs.runCommand "secureboot-release-input-test" { nativeBuildInputs = [ pkgs.python3 ]; } ''
            python3 ${./nix/tests/secureboot-release-input.py} ${./nix/secureboot-release-input.py}
            touch $out
          '';
          sysupdate-path-swap = pkgs.callPackage ./nix/tests/sysupdate-path-swap.nix { };
        };
        requiredLinuxChecks = [
          "secureboot-release-input"
          "sysupdate-path-swap"
          "macos-guest-security"
        ];
        missingLinuxChecks = lib.filter (name: !(builtins.hasAttr name linuxChecks)) requiredLinuxChecks;
        guest = import ./nix/guest { inherit pkgs; };

        # Every config repo in nix/clusters/ becomes a bootable dev cluster:
        # a directory of VM launchers, one per node (see nix/dev/cluster.sh).
        devClusters = lib.mapAttrs (
          name: _:
          let
            cluster = import ./nix/cluster.nix {
              inherit pkgs name;
              configDir = ./nix/clusters/${name};
              dev = true;
            };
          in
          pkgs.linkFarm "anastro-cluster-${name}" (
            lib.mapAttrsToList (node: cfg: {
              name = node;
              path = cfg.system.build.vm;
            }) cluster.nodes
          )
        ) (lib.filterAttrs (_: t: t == "directory") (builtins.readDir ./nix/clusters));
      in
      {
        packages = {
          default = pkgs.callPackage ./nix/package.nix {
            gitRev = self.shortRev or self.dirtyShortRev or null;
          };
          # The web UI that `default` embeds (§15.1).
          web = pkgs.callPackage ./nix/web.nix { };
        }
        # Linux only: efitools.
        // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
          secureboot-keys = pkgs.callPackage ./nix/secureboot-keys.nix { };
          # What machines boot (§14.2): kernel, rootfs.img, cmdline.
          guest-base = guest.base;
          # The desktop app (§15.6); on macOS, `just desktop-bundle`.
          desktop = pkgs.callPackage ./nix/desktop.nix { };
        };

        legacyPackages = {
          inherit vmTests devClusters;
        }
        // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
          inherit guest;
          # Nodes in containers with /dev/kvm: `just kvm-e2e`, `just kvm-cluster`.
          kvmE2e = import ./nix/kvm-e2e { inherit pkgs; };
        };

        # Linux runs the VM tests plus standalone regressions as ordinary checks;
        # on macOS, run VM tests with `just vm-test` and skip Linux-only checks.
        checks = portableChecks // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux (
          assert lib.assertMsg (missingLinuxChecks == [ ])
            "required Linux flake checks missing: ${lib.concatStringsSep ", " missingLinuxChecks}";
          linuxChecks
        );

        devShells.default = pkgs.mkShell {
          ANASTRO_FIXTURE_CLANG = lib.getExe pkgs.llvmPackages.clang-unwrapped;
          packages = [
            pkgs.rustup
            pkgs.cargo-deny
            pkgs.pkg-config
            pkgs.glib
            pkgs.cargo-nextest
            pkgs.sqlx-cli
            pkgs.just
            pkgs.nodejs
            pkgs.pnpm
            pkgs.oasdiff
            pkgs.vde2
            pkgs.cargo-zigbuild
            pkgs.bazelisk # docs/bazel.md
            pkgs.zig
            pkgs.llvm # llvm-objcopy: the dev cluster's binaries, stripped
            pkgs.llvmPackages.clang-unwrapped # deterministic signed-UKI test fixture
            pkgs.lld
            pkgs.osslsigncode
            postgresql
          ]
          ++ lib.optionals pkgs.stdenv.hostPlatform.isLinux [
            pkgs.webkitgtk_4_1
            pkgs.gtk3
            pkgs.librsvg
            pkgs.libayatana-appindicator
          ];
          shellHook = ''
            export ANASTRO_DATABASE_URL="postgres:///anastro?host=$PWD/.data/pg&user=anastro"
            export DATABASE_URL="$ANASTRO_DATABASE_URL"
          '';
        };
      }
    );
}
