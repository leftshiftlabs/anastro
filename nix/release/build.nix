# A project release for one architecture (scripts/release-build.sh): the stock
# node image with the tag's version and generation, running a package that
# reports the commit it was built from. `src` is the flake reference, such as
# git+file:///path/to/anastro?rev=<commit>; getFlake needs --impure.
{
  src,
  arch,
  version,
  generation,
}:
let
  flake = builtins.getFlake src;
  node = flake.nixosConfigurations."node-${arch}".extendModules {
    modules = [
      {
        anastro.image = { inherit version generation; };
        services.anastro.package = flake.packages."${arch}-linux".default;
      }
    ];
  };
in
node.config.system.build
