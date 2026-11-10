# The KVM dev cluster's nodes (`just kvm-cluster`, cluster.sh): the container
# node of nix/kvm-e2e, with the workspaces store on cp1, and like the VM dev
# cluster's (nix/dev/node.nix), apid's HTTP on every address, the web UI and
# the first admin from what cluster.sh shares at /anastro-e2e.
{ pkgs, ... }:

{
  anastro.container.storeHost = "cp1";

  services.anastro = {
    apid.listen = "0.0.0.0:7443";
    apid.uiDir = "/anastro-e2e/ui";
    # This machine's device key becomes the first admin.
    bootstrapAdminFile = "/anastro-e2e/bootstrap-admin";
  };
  networking.firewall.allowedTCPPorts = [ 7443 ];
  # The three nodes share Colima's kernel, and so its one watchdog, which only
  # one Patroni could hold.
  systemd.services.anastro-machined.environment.ANASTRO_PATRONI_WATCHDOG = "false";

  # node.worker.vm_disk (repo/nodes): the container has no disk of its own to
  # give machines, so a sparse file, which the host agent formats and mounts.
  systemd.services.anastro-cluster-vm-disk = {
    wantedBy = [ "multi-user.target" ];
    before = [ "anastro-machined.service" ];
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
    };
    script = ''
      [ -e /var/lib/anastro-vm-disk.img ] || ${pkgs.coreutils}/bin/truncate -s 20G /var/lib/anastro-vm-disk.img
    '';
  };
}
