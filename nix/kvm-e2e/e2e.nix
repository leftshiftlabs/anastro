# The KVM end-to-end lane's additions to its nodes (node.nix): the
# workspaces store on node1, and threads' model.
{ lib, pkgs, ... }:

{
  anastro.container.storeHost = "node1";

  # Threads' model (test-threads.sh): an OpenAI-compatible server answering
  # from scripts in the messages, which the operator links as an API-key
  # account at a plain-http base URL, so apid has to allow one (§17.1).
  systemd.services.anastro-e2e-model = {
    # Where the gateway (apid) runs.
    unitConfig.ConditionHost = "node1";
    wantedBy = [ "multi-user.target" ];
    serviceConfig = {
      ExecStart = "${lib.getExe pkgs.nodejs} ${./fake-model.ts}";
      DynamicUser = true;
      Restart = "always";
    };
  };
  systemd.services.anastro-apid.environment.ANASTRO_INFERENCE_ALLOW_HTTP = "true";
  systemd.services.anastro-agents.environment.ANASTRO_AGENTS_DEFAULT_MODEL = "e2e";
}
