{
  lib,
  pkgs,
  source,
}:

let
  requiredFiles = [
    "PK.auth"
    "KEK.auth"
    "db.auth"
    "db.crt"
    "tpm2-pcr-public-key.pem"
  ];
  sortedRequiredFiles = builtins.sort builtins.lessThan requiredFiles;
  textFiles = {
    "db.crt" = 16 * 1024;
    "tpm2-pcr-public-key.pem" = 16 * 1024;
  };
  invalidDirectoryMessage = "anastro.image.secureBoot.publicKeys must be a literal Nix path to a directory containing exactly PK.auth, KEK.auth, db.auth, db.crt and tpm2-pcr-public-key.pem as regular non-symlink files";

  sourceIsPath = builtins.typeOf source == "path";
  directoryAttempt =
    if sourceIsPath then
      builtins.tryEval (builtins.readDir source)
    else
      {
        success = false;
        value = { };
      };
  directoryEntries = directoryAttempt.value;

  # readDir follows its argument when that argument is a symlink. Walk from
  # the filesystem root so a symlink in the supplied directory path cannot
  # hide that fact.
  pathComponents = lib.filter (component: component != "") (lib.splitString "/" (toString source));
  pathHasOnlyDirectories =
    let
      walk =
        current: remaining:
        if remaining == [ ] then
          true
        else
          let
            component = builtins.head remaining;
            entriesAttempt = builtins.tryEval (builtins.readDir current);
            entryType = if entriesAttempt.success then entriesAttempt.value.${component} or null else null;
          in
          entryType == "directory" && walk (current + "/${component}") (builtins.tail remaining);
    in
    sourceIsPath && walk /. pathComponents;
  directoryShapeIsSafe =
    directoryAttempt.success
    && pathHasOnlyDirectories
    && builtins.attrNames directoryEntries == sortedRequiredFiles
    && lib.all (name: directoryEntries.${name} == "regular") requiredFiles;
  textContentIsSafe =
    directoryShapeIsSafe
    && lib.all (
      name:
      let
        content = builtins.readFile (source + "/${name}");
      in
      builtins.stringLength content > 0
      && builtins.stringLength content <= textFiles.${name}
      && !(lib.hasInfix "PRIVATE KEY" content)
    ) (builtins.attrNames textFiles);

  sourceFiles = lib.genAttrs requiredFiles (
    name:
    builtins.path {
      path = source + "/${name}";
      name = "anastro-secureboot-${name}";
      recursive = false;
    }
  );
  validator = pkgs.writeText "validate-secureboot-public.py" (
    builtins.readFile ./validate-secureboot-public.py
  );
in
if !textContentIsSafe then
  throw invalidDirectoryMessage
else
  pkgs.runCommand "anastro-secureboot-public"
    {
      nativeBuildInputs = [
        pkgs.buildPackages.openssl
        pkgs.buildPackages.python3
      ];
    }
    ''
      python3 ${validator} "$(command -v openssl)" "$out" \
        ${lib.escapeShellArgs (map (name: sourceFiles.${name}) requiredFiles)}
    ''
