{
  description = "Anastro";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
  };

  outputs =
    {
      self,
      nixpkgs,
      flake-utils,
    }:
    {
      nixosModules.default = ./nix/modules/anastro.nix;
    }
    // flake-utils.lib.eachDefaultSystem (
      system:
      let
        pkgs = nixpkgs.legacyPackages.${system};
        inherit (pkgs) lib;
        postgresql = pkgs.postgresql_17;

        vmTests = import ./nix/tests { inherit pkgs; };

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
        packages.default = pkgs.callPackage ./nix/package.nix {
          gitRev = self.shortRev or self.dirtyShortRev or null;
        };

        legacyPackages = { inherit vmTests devClusters; };

        # On Linux the VM tests are ordinary checks; on macOS run them with `just vm-test`.
        checks = lib.optionalAttrs pkgs.stdenv.isLinux (
          lib.mapAttrs' (n: t: lib.nameValuePair "vm-${n}" t) vmTests
        );

        devShells.default = pkgs.mkShell {
          packages = [
            pkgs.rustup
            pkgs.cargo-nextest
            pkgs.sqlx-cli
            pkgs.just
            pkgs.bun
            pkgs.nodejs_22
            pkgs.pnpm
            pkgs.oasdiff
            pkgs.vde2
            pkgs.cargo-zigbuild
            pkgs.zig
            postgresql
          ];
          shellHook = ''
            export ANASTRO_DATABASE_URL="postgres:///anastro?host=$PWD/.data/pg&user=anastro"
            export DATABASE_URL="$ANASTRO_DATABASE_URL"
          '';
        };
      }
    );
}
