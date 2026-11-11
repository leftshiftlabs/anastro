# The KVM dev cluster's nodes (`just kvm-cluster`, cluster.sh): the container
# node of nix/kvm-e2e, with the workspaces store on cp1, and like the VM dev
# cluster's (nix/dev/node.nix), apid's HTTP on every address, the web UI and
# the first admin from what cluster.sh shares at /anastro-e2e.
{ lib, pkgs, ... }:

let
  agents = pkgs.callPackage ../agents.nix { };
in
{
  anastro.container.storeHost = "cp1";

  services.anastro = {
    apid.listen = "0.0.0.0:7443";
    apid.uiDir = "/anastro-e2e/ui";
    # The sidecar's sources as `deploy` shares them, on the image's Bun and
    # dependencies; the image's own until the first deploy.
    agentsPackage = pkgs.writeShellScriptBin "anastro-agents" ''
      [ -f /anastro-e2e/agents/src/main.ts ] || exec ${lib.getExe agents} "$@"
      d=$(${pkgs.coreutils}/bin/mktemp -d)
      ${pkgs.coreutils}/bin/cp -R /anastro-e2e/agents/package.json /anastro-e2e/agents/src "$d/"
      ${pkgs.coreutils}/bin/ln -s ${agents.nodeModules}/node_modules "$d/node_modules"
      exec ${lib.getExe agents.bun} "$d/src/main.ts" "$@"
    '';
    # This machine's device key becomes the first admin.
    bootstrapAdminFile = "/anastro-e2e/bootstrap-admin";
  };
  networking.firewall.allowedTCPPorts = [ 7443 ];
  # The three nodes share Colima's kernel, and so its one watchdog, which only
  # one Patroni could hold.
  systemd.services.anastro-machined.environment.ANASTRO_PATRONI_WATCHDOG = "false";

  # node.worker.vm_disk (repo/nodes): the container has no disk of its own to
  # give machines, so a sparse file, which the host agent formats and mounts.
  # Big enough for a machine of the default size (a 20 GiB disk) and then
  # some. One an older system made smaller grows, filesystem and all, as long
  # as the host agent hasn't mounted it yet.
  systemd.services.anastro-cluster-vm-disk = {
    wantedBy = [ "multi-user.target" ];
    before = [ "anastro-machined.service" ];
    path = [
      pkgs.coreutils
      pkgs.e2fsprogs
      pkgs.util-linux
    ];
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
    };
    script = ''
      img=/var/lib/anastro-vm-disk.img
      size=64G
      if [ ! -e "$img" ]; then
        truncate -s "$size" "$img"
      elif [ "$(stat -c %s "$img")" -lt "$(numfmt --from=iec "$size")" ] && [ -z "$(losetup -j "$img")" ]; then
        truncate -s "$size" "$img"
        if [ "$(blkid -o value -s TYPE "$img" || true)" = ext4 ]; then
          e2fsck -f -y "$img" || [ $? -le 1 ]
          resize2fs "$img"
        fi
        echo "grew $img to $size"
      fi
    '';
  };
}
